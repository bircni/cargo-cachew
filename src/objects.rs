//! Finds the object files that a test binary was linked from.
//!
//! On macOS, debug info names them. On Linux, rustc deletes the object files of the test itself,
//! but incremental builds keep a copy, and those of dependencies stay in their `.rlib` files. The
//! symbol table of the binary has the names of all of them.

use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context as _, ensure};
use object::{
    BinaryFormat, Object as _, ObjectSymbol as _, SymbolKind,
    read::{ReadCache, archive::ArchiveFile},
};

pub struct ObjectFile {
    /// Can be an archive.
    pub path: PathBuf,
    pub data: Vec<u8>,
    /// Tells apart several versions of an object: what the binary was linked from always has the
    /// same origin. Empty if there is only one version.
    pub origin: String,
}

pub struct Objects {
    pub files: Vec<ObjectFile>,
    /// What the binary takes from shared libraries. `None` if that is not known.
    pub shared: Option<HashSet<String>>,
}

impl Objects {
    pub fn find(binary: &Path) -> anyhow::Result<Self> {
        let data = fs::read(binary)?;
        let linked = fs::metadata(binary)?.modified()?;
        let file = object::File::parse(&*data)?;
        if file.format() == BinaryFormat::Elf {
            from_target_dir(binary, &file, linked)
        } else {
            Ok(Self {
                files: from_debug_info(&file, linked)?,
                shared: None,
            })
        }
    }
}

/// A newer file is not the one that was linked.
fn ensure_older(path: &Path, linked: SystemTime) -> anyhow::Result<()> {
    ensure!(
        fs::metadata(path)?.modified()? <= linked,
        "{} is newer than the test binary",
        path.display()
    );
    Ok(())
}

fn from_debug_info(file: &object::File<'_>, linked: SystemTime) -> anyhow::Result<Vec<ObjectFile>> {
    let map = file.object_map();
    ensure!(
        !map.objects().is_empty(),
        "the binary does not name its object files (this needs debug info, and macOS or Linux)"
    );
    // Sorted, so that the order does not depend on the linker.
    let mut members: BTreeMap<PathBuf, Vec<Option<Vec<u8>>>> = BTreeMap::new();
    for object in map.objects() {
        let path = PathBuf::from(String::from_utf8(object.path().to_vec())?);
        members
            .entry(path)
            .or_default()
            .push(object.member().map(<[u8]>::to_vec));
    }
    let mut files = Vec::new();
    let mut add = |path: &Path, data| {
        files.push(ObjectFile {
            path: path.to_owned(),
            data,
            origin: String::new(),
        });
    };
    for (path, members) in members {
        let context = || format!("cannot use object file {}", path.display());
        let data = fs::read(&path).with_context(context)?;
        ensure_older(&path, linked)?;
        if members.iter().all(Option::is_none) {
            add(&path, data);
            continue;
        }
        let archive = ArchiveFile::parse(&*data).with_context(context)?;
        let mut found = 0;
        for member in archive.members() {
            let member = member?;
            if members.iter().flatten().any(|name| name == member.name()) {
                add(&path, member.data(&*data)?.to_vec());
                found += 1;
            }
        }
        ensure!(
            found >= members.len(),
            "{} lacks an object file",
            path.display()
        );
    }
    Ok(files)
}

/// There can be several versions of a library, for example after `RUSTFLAGS` changed, and nothing
/// says which one was linked. So all of them are used, each with its origin. The name of the binary
/// depends on the same settings as those of the libraries, and thus stands for the choice.
///
/// Objects that are not found do no harm: a test that needs them has no hash.
fn from_target_dir(
    binary: &Path,
    file: &object::File<'_>,
    linked: SystemTime,
) -> anyhow::Result<Objects> {
    let mut units = HashSet::new();
    let mut defined = HashSet::new();
    for symbol in file.symbols() {
        if symbol.kind() == SymbolKind::File {
            units.insert(symbol.name()?);
        } else if symbol.is_definition() {
            defined.insert(symbol.name()?);
        }
    }
    ensure!(!units.is_empty(), "the binary has no symbol table");
    let profile = binary
        .ancestors()
        .find(|dir| dir.join("incremental").is_dir())
        .context("this needs incremental compilation")?;
    let name = binary.file_name().unwrap_or_default().display();
    let origin = |path: &Path| {
        let path = path.strip_prefix(profile).unwrap_or(path);
        format!("{name} {}", path.display())
    };

    let mut files = Vec::new();
    let mut in_libraries = HashSet::new();
    for path in libraries(profile)? {
        let context = || format!("cannot use library {}", path.display());
        // Libraries can be large, and most of their contents are not needed.
        let cache = ReadCache::new(File::open(&path).with_context(context)?);
        let archive = ArchiveFile::parse(&cache).with_context(context)?;
        for member in archive.members() {
            let member = member.with_context(context)?;
            let name = String::from_utf8_lossy(member.name());
            if let Some(name) = name.strip_suffix(".rcgu.o") {
                let Some(unit) = unit_of(name, &units) else {
                    continue;
                };
                in_libraries.insert(unit);
            } else if !name.ends_with(".o")
                || !defines_any(member.data(&cache).with_context(context)?, &defined)
            {
                continue;
            }
            ensure_older(&path, linked)?;
            files.push(ObjectFile {
                path: path.clone(),
                data: member.data(&cache)?.to_vec(),
                origin: origin(&path),
            });
        }
    }

    // What remains belongs to the test itself: incremental/<crate>/<session>/<unit>.o
    let mut seen = HashSet::new();
    for path in entries(&profile.join("incremental"), 3)? {
        let unit = path.file_stem().and_then(|stem| stem.to_str());
        let Some(unit) = unit.filter(|unit| units.contains(unit) && !in_libraries.contains(unit))
        else {
            continue;
        };
        let is_unfinished = path.parent().is_some_and(|session| {
            let name = session.as_os_str().as_encoded_bytes();
            name.ends_with(b"-working")
        });
        if is_unfinished || path.extension().is_none_or(|extension| extension != "o") {
            continue;
        }
        ensure!(
            seen.insert(unit.to_owned()),
            "there are several versions of their object files"
        );
        ensure_older(&path, linked)?;
        files.push(ObjectFile {
            data: fs::read(&path)?,
            // Each unit exists once, and the names of sessions change with every compilation.
            origin: origin(Path::new(unit)),
            path,
        });
    }
    ensure!(!seen.is_empty(), "this needs incremental compilation");
    files.sort_by(|a, b| a.origin.cmp(&b.origin));

    let shared = file
        .dynamic_symbols()
        .filter(object::ObjectSymbol::is_undefined)
        .map(|symbol| Ok(symbol.name()?.to_owned()))
        .collect::<anyhow::Result<_>>()?;
    Ok(Objects {
        files,
        shared: Some(shared),
    })
}

/// Older versions of Cargo use `deps/`, newer ones `build/<package>/<hash>/out/`.
fn libraries(profile: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut paths = entries(&profile.join("deps"), 1)?;
    paths.extend(entries(&profile.join("build"), 4)?);
    paths.retain(|path| {
        path.extension()
            .is_some_and(|extension| extension == "rlib")
    });
    Ok(paths)
}

/// The unit of a member `<crate>.<unit>` or `<crate>.<unit>.<session>`, if it was linked.
fn unit_of<'a>(member: &str, units: &HashSet<&'a str>) -> Option<&'a str> {
    let (_, unit) = member.split_once('.')?;
    let without_session = || units.get(unit.rsplit_once('.')?.0);
    units.get(unit).or_else(without_session).copied()
}

/// Objects of other languages have no unique names.
fn defines_any(data: &[u8], names: &HashSet<&str>) -> bool {
    object::File::parse(data).is_ok_and(|file| {
        file.symbols().any(|symbol| {
            symbol.is_global()
                && symbol.is_definition()
                && symbol.name().is_ok_and(|name| names.contains(name))
        })
    })
}

/// The paths at a depth below a directory, which does not have to exist.
fn entries(dir: &Path, depth: usize) -> anyhow::Result<Vec<PathBuf>> {
    let mut level = vec![dir.to_owned()];
    for _ in 0..depth {
        let mut next = Vec::new();
        for dir in level.iter().filter(|path| path.is_dir()) {
            for entry in fs::read_dir(dir)? {
                next.push(entry?.path());
            }
        }
        level = next;
    }
    Ok(level)
}
