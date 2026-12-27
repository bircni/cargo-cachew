//! Hashes the compiled code and data that each test of a binary can reach.
//!
//! The object files behind a test binary consist of atoms: functions and constants, linked by
//! relocations. Whatever a test can execute or read from memory is reachable through these links,
//! including trait objects and function pointers. If none of it changed, the test behaves the
//! same, provided that its other inputs are the same too. The caller has to take care of those.

use std::{
    collections::{BTreeMap, HashMap, HashSet, hash_map::Entry},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, bail, ensure};
use object::{
    FileFlags, Object as _, ObjectSection as _, ObjectSymbol as _, RelocationKind,
    RelocationTarget, SectionIndex, SectionKind, SymbolIndex, read::archive::ArchiveFile,
};

/// Set in Mach-O files whose symbols can be moved independently of each other.
const SUBSECTIONS_VIA_SYMBOLS: u32 = 0x2000;

/// C functions that start programs or load code, which is then out of sight.
const ESCAPES: &[&str] = &[
    "fork",
    "vfork",
    "system",
    "popen",
    "posix_spawn",
    "posix_spawnp",
    "execl",
    "execle",
    "execlp",
    "execv",
    "execve",
    "execvp",
    "dlopen",
    "dlsym",
    "NSClassFromString",
    "objc_getClass",
];

#[derive(Default)]
struct Atom {
    names: Vec<String>,
    is_code: bool,
    data: Vec<u8>,
    edges: Vec<Edge>,
}

struct Edge {
    offset: u64,
    /// The kind of relocation and its addend.
    detail: String,
    target: Target,
}

enum Target {
    Atom(usize),
    /// Resolved to all definitions with this name, or else to code outside of the objects.
    Name(String),
}

/// What a test binary was linked from.
pub struct Binary {
    atoms: Vec<Atom>,
    globals: HashMap<String, Vec<usize>>,
    /// Code that runs before any test.
    initializers: Vec<usize>,
    /// Symbols of the standard library. The toolchain version stands for their code.
    std_symbols: HashSet<String>,
}

/// The outcome for one test.
#[derive(Debug, PartialEq, Eq)]
pub enum Reach {
    Hash(String),
    /// The test can do things that the hash does not cover.
    Unknown(&'static str),
}

impl Binary {
    pub fn load(path: &Path, std_libs: &Path) -> anyhow::Result<Self> {
        let data = fs::read(path)?;
        let linked = fs::metadata(path)?.modified()?;
        let file = object::File::parse(&*data)?;
        let map = file.object_map();
        ensure!(
            !map.objects().is_empty(),
            "the binary does not name its object files (this needs macOS and debug info)"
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

        let mut binary = Self {
            atoms: Vec::new(),
            globals: HashMap::new(),
            initializers: Vec::new(),
            std_symbols: std_symbols(std_libs)?,
        };
        for (path, members) in members {
            let context = || format!("cannot use object file {}", path.display());
            let data = fs::read(&path).with_context(context)?;
            let modified = fs::metadata(&path)?.modified()?;
            ensure!(
                modified <= linked,
                "{} is newer than the test binary",
                path.display()
            );
            if members.iter().all(Option::is_none) {
                binary.add_object(&data).with_context(context)?;
                continue;
            }
            let archive = ArchiveFile::parse(&*data).with_context(context)?;
            let mut found = 0;
            for member in archive.members() {
                let member = member?;
                if members.iter().flatten().any(|name| name == member.name()) {
                    binary
                        .add_object(member.data(&*data)?)
                        .with_context(context)?;
                    found += 1;
                }
            }
            ensure!(
                found >= members.len(),
                "{} lacks an object file",
                path.display()
            );
        }
        Ok(binary)
    }

    fn add_object(&mut self, data: &[u8]) -> anyhow::Result<()> {
        let file = object::File::parse(data)?;
        let divisible = matches!(file.flags(), FileFlags::MachO { flags, .. } if flags.0 & SUBSECTIONS_VIA_SYMBOLS != 0);
        let mut symbols: HashMap<SectionIndex, Vec<(u64, SymbolIndex)>> = HashMap::new();
        for symbol in file.symbols() {
            if let Some(section) = symbol.section_index() {
                symbols
                    .entry(section)
                    .or_default()
                    .push((symbol.address(), symbol.index()));
            }
        }

        let mut atom_of_symbol = HashMap::new();
        let mut layout: HashMap<SectionIndex, Vec<(u64, usize)>> = HashMap::new();
        let mut sections = Vec::new();
        for section in file.sections() {
            let name = section.name()?;
            let debug = section.segment_name()? == Some("__DWARF");
            if debug || matches!(name, "__compact_unwind" | "__eh_frame") {
                continue;
            }
            let (start, end) = (section.address(), section.address() + section.size());
            let own = symbols.remove(&section.index()).unwrap_or_default();
            let mut cuts = vec![start];
            if divisible {
                cuts.extend(own.iter().map(|&(address, _)| address));
            }
            cuts.sort_unstable();
            cuts.dedup();
            let bytes = section.data()?;
            let mut atoms = Vec::with_capacity(cuts.len());
            for (index, &from) in cuts.iter().enumerate() {
                let to = cuts.get(index + 1).copied().unwrap_or(end);
                let data = if bytes.is_empty() {
                    // Zero-initialized memory only has a size.
                    (to - from).to_le_bytes().to_vec()
                } else {
                    let range = usize::try_from(from - start)?..usize::try_from(to - start)?;
                    bytes
                        .get(range)
                        .context("symbol outside of its section")?
                        .to_vec()
                };
                atoms.push((from, self.atoms.len()));
                self.atoms.push(Atom {
                    is_code: section.kind() == SectionKind::Text,
                    data,
                    ..Atom::default()
                });
            }
            for (address, index) in own {
                let (_, atom) = containing(&atoms, address)?;
                atom_of_symbol.insert(index, atom);
                let symbol = file.symbol_by_index(index)?;
                let name = symbol.name()?.to_owned();
                if symbol.is_global() {
                    self.globals.entry(name.clone()).or_default().push(atom);
                }
                self.atom(atom)?.names.push(name);
            }
            if name == "__mod_init_func" {
                self.initializers
                    .extend(atoms.iter().map(|&(_, atom)| atom));
            }
            layout.insert(section.index(), atoms);
            sections.push(section);
        }

        for section in sections {
            self.add_edges(&file, &section, &layout, &atom_of_symbol)?;
        }
        Ok(())
    }

    fn add_edges(
        &mut self,
        file: &object::File<'_>,
        section: &object::Section<'_, '_>,
        layout: &HashMap<SectionIndex, Vec<(u64, usize)>>,
        atom_of_symbol: &HashMap<SymbolIndex, usize>,
    ) -> anyhow::Result<()> {
        let atoms = layout.get(&section.index()).context("unknown section")?;
        for (offset, relocation) in section.relocations() {
            let address = section.address() + offset;
            let (start, from) = containing(atoms, address)?;
            let target = match relocation.target() {
                RelocationTarget::Symbol(index) => match atom_of_symbol.get(&index) {
                    Some(&atom) => Target::Atom(atom),
                    None => Target::Name(file.symbol_by_index(index)?.name()?.to_owned()),
                },
                RelocationTarget::Section(index) => {
                    // The address of the target is stored in place.
                    ensure!(
                        relocation.kind() == RelocationKind::Absolute && relocation.size() == 64,
                        "unsupported relocation {relocation:?}"
                    );
                    let at = usize::try_from(address - start)?;
                    let bytes = self.atom(from)?.data.get(at..at + 8);
                    let bytes = bytes.context("relocation outside of its section")?;
                    let target = u64::from_le_bytes(bytes.try_into()?);
                    let atoms = layout
                        .get(&index)
                        .context("relocation to unknown section")?;
                    Target::Atom(containing(atoms, target)?.1)
                }
                RelocationTarget::Absolute | _ => {
                    bail!("unsupported relocation {relocation:?}")
                }
            };
            let detail = format!("{:?} {}", relocation.flags(), relocation.addend());
            self.atom(from)?.edges.push(Edge {
                offset: address - start,
                detail: without_symbol_number(&detail),
                target,
            });
        }
        Ok(())
    }

    fn atom(&mut self, index: usize) -> anyhow::Result<&mut Atom> {
        self.atoms.get_mut(index).context("unknown atom")
    }

    /// Hashes what each of the tests can reach.
    pub fn tests<'t>(
        &self,
        tests: impl IntoIterator<Item = &'t str>,
    ) -> anyhow::Result<BTreeMap<String, Reach>> {
        // The harness calls each test through a closure in a constant with the name of the test.
        let mut roots: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, atom) in self.atoms.iter().enumerate() {
            for name in &atom.names {
                let name = demangle(name);
                let path = name.strip_suffix("::{closure#0}");
                let path = path.or_else(|| name.strip_suffix("::{{closure}}"));
                if let Some((_, path)) = path.and_then(|path| path.split_once("::")) {
                    roots.entry(path.to_owned()).or_default().push(index);
                }
            }
        }
        let mut referrers: HashMap<usize, Vec<usize>> = HashMap::new();
        for (index, atom) in self.atoms.iter().enumerate() {
            for edge in &atom.edges {
                for &target in self.definitions(&edge.target) {
                    referrers.entry(target).or_default().push(index);
                }
            }
        }
        let mut results = BTreeMap::new();
        for test in tests {
            let reach = match roots.get(test) {
                None => Reach::Unknown("their code was not found"),
                Some(roots) => match self.descriptions(roots, &referrers) {
                    descriptions if descriptions.is_empty() => {
                        Reach::Unknown("their description was not found")
                    }
                    descriptions => {
                        let start = roots.iter().chain(&descriptions).chain(&self.initializers);
                        self.hash(start.copied())?
                    }
                },
            };
            results.insert(test.to_owned(), reach);
        }
        Ok(results)
    }

    /// Finds the constants that describe a test, for example whether it should panic. They refer
    /// to its closure, either directly or through a generated `call_once` function.
    fn descriptions(&self, roots: &[usize], referrers: &HashMap<usize, Vec<usize>>) -> Vec<usize> {
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        let mut pending = roots.to_vec();
        while let Some(atom) = pending.pop() {
            for &referrer in referrers.get(&atom).into_iter().flatten() {
                let Some(atom) = self.atoms.get(referrer).filter(|_| seen.insert(referrer)) else {
                    continue;
                };
                if !atom.is_code {
                    found.push(referrer);
                } else if atom.names.iter().any(|name| name.contains("call_once")) {
                    pending.push(referrer);
                }
            }
        }
        found.sort_unstable();
        found
    }

    fn definitions<'a>(&'a self, target: &'a Target) -> &'a [usize] {
        match target {
            Target::Atom(atom) => std::slice::from_ref(atom),
            Target::Name(name) => self.globals.get(name).map_or(&[], Vec::as_slice),
        }
    }

    /// Hashes everything reachable. Atoms are numbered in the order of discovery and not named,
    /// because the names of constants contain counters that change with unrelated code.
    fn hash(&self, start: impl Iterator<Item = usize>) -> anyhow::Result<Reach> {
        let mut numbers = HashMap::new();
        let mut queue = Vec::new();
        let mut number = |atom: usize, queue: &mut Vec<usize>| match numbers.entry(atom) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                queue.push(atom);
                *entry.insert(queue.len())
            }
        };
        for atom in start {
            number(atom, &mut queue);
        }
        let mut hasher = blake3::Hasher::new();
        let mut next = 0;
        while let Some(&index) = queue.get(next) {
            next += 1;
            let atom = self.atoms.get(index).context("unknown atom")?;
            if atom.names.iter().any(|name| escapes(name)) {
                return Ok(Reach::Unknown("they can start other programs"));
            }
            hasher.update(&(atom.data.len() as u64).to_le_bytes());
            hasher.update(&atom.data);
            for edge in &atom.edges {
                let definitions = self.definitions(&edge.target);
                let count = definitions.len();
                hasher.update(format!("\0{} {} {count}\0", edge.offset, edge.detail).as_bytes());
                for &definition in definitions {
                    hasher.update(&(number(definition, &mut queue) as u64).to_le_bytes());
                }
                if let (Target::Name(name), []) = (&edge.target, definitions) {
                    if escapes(name) {
                        return Ok(Reach::Unknown("they can start other programs"));
                    }
                    if !self.is_known(name) {
                        return Ok(Reach::Unknown("they use code without debug info"));
                    }
                    hasher.update(name.as_bytes());
                }
            }
        }
        Ok(Reach::Hash(hasher.finalize().to_hex().to_string()))
    }

    /// Whether other inputs stand for the code behind an external name: the toolchain for the
    /// standard library, and the system or a versioned dependency for C.
    fn is_known(&self, name: &str) -> bool {
        // Linker-defined symbols give access to whole sections, as `linkme` does.
        if name.contains("section$") || name.contains("segment$") {
            return false;
        }
        self.std_symbols.contains(name)
            || rustc_demangle::try_demangle(strip_underscore(name)).is_err()
            || demangle(name).starts_with("__rustc::")
    }
}

/// The atom that contains an address, with its start.
fn containing(atoms: &[(u64, usize)], address: u64) -> anyhow::Result<(u64, usize)> {
    let after = atoms.partition_point(|&(start, _)| start <= address);
    let index = after.checked_sub(1).context("address before its section")?;
    atoms
        .get(index)
        .copied()
        .context("address outside of its section")
}

/// Relocation flags include the number of the symbol, which changes with unrelated code.
fn without_symbol_number(detail: &str) -> String {
    detail
        .split(", ")
        .filter(|part| !part.contains("r_symbolnum") && !part.contains("r_address"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn strip_underscore(name: &str) -> &str {
    name.strip_prefix('_').unwrap_or(name)
}

fn demangle(name: &str) -> String {
    format!("{:#}", rustc_demangle::demangle(strip_underscore(name)))
}

fn escapes(name: &str) -> bool {
    if ESCAPES.contains(&strip_underscore(name)) {
        return true;
    }
    // Demangling is slow, and mangled names contain the parts as they are.
    name.contains("process")
        && ["Command", "Child"].iter().any(|kind| name.contains(kind))
        && demangle(name).contains("std::process::")
}

fn std_symbols(std_libs: &Path) -> anyhow::Result<HashSet<String>> {
    let mut symbols = HashSet::new();
    for entry in fs::read_dir(std_libs).context("standard library not found")? {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "rlib") {
            continue;
        }
        let data = fs::read(&path)?;
        let archive = ArchiveFile::parse(&*data)?;
        for member in archive.members() {
            // The metadata member is not an object file.
            let Ok(file) = object::File::parse(member?.data(&*data)?) else {
                continue;
            };
            for symbol in file
                .symbols()
                .filter(|symbol| symbol.is_definition() || symbol.is_global())
            {
                if symbol.section_index().is_some() {
                    symbols.insert(symbol.name()?.to_owned());
                }
            }
        }
    }
    Ok(symbols)
}
