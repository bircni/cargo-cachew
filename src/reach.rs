//! Hashes the compiled code and data that each test of a binary can reach.
//!
//! The object files behind a test binary consist of atoms: functions and constants, linked by
//! relocations. Whatever a test can execute or read from memory is reachable through these links,
//! including trait objects and function pointers. If none of it changed, the test behaves the
//! same, provided that its other inputs are the same too. The caller has to take care of those.

use std::{
    collections::{BTreeMap, HashMap, HashSet, hash_map::Entry},
    fs,
    path::Path,
};

use anyhow::{Context as _, bail, ensure};
use object::{
    FileFlags, Object as _, ObjectSection as _, ObjectSymbol as _, RelocationKind,
    RelocationTarget, SectionFlags, SectionIndex, SectionKind, SymbolIndex, SymbolKind, elf,
    read::archive::ArchiveFile,
};

use crate::objects::Objects;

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
    "execvpe",
    "execveat",
    "fexecve",
    "clone",
    "dlopen",
    "dlmopen",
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
    /// Where the object comes from, as an index into `Binary::origins`.
    origin: usize,
}

struct Edge {
    offset: u64,
    /// The kind of relocation and its addend.
    detail: String,
    target: Target,
}

/// A position in an atom, which matters if it contains more than one function or constant.
#[derive(Clone, Copy)]
struct Place {
    atom: usize,
    offset: u64,
}

enum Target {
    Place(Place),
    /// Resolved to all definitions with this name, or else to code outside of the objects.
    Name(String),
}

/// What a test binary was linked from.
pub struct Binary {
    atoms: Vec<Atom>,
    origins: Vec<String>,
    globals: HashMap<String, Vec<Place>>,
    /// Code that runs before any test.
    initializers: Vec<usize>,
    /// Symbols of the standard library. The toolchain version stands for their code.
    std_symbols: HashSet<String>,
    /// What comes from shared libraries, if that is known.
    shared: Option<HashSet<String>>,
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
        let objects = Objects::find(path)?;
        let mut binary = Self {
            atoms: Vec::new(),
            origins: Vec::new(),
            globals: HashMap::new(),
            initializers: Vec::new(),
            std_symbols: std_symbols(std_libs)?,
            shared: objects.shared,
        };
        for file in objects.files {
            binary.origins.push(file.origin);
            binary
                .add_object(&file.data)
                .with_context(|| format!("cannot use object file {}", file.path.display()))?;
        }
        Ok(binary)
    }

    fn add_object(&mut self, data: &[u8]) -> anyhow::Result<()> {
        let file = object::File::parse(data)?;
        let divisible = matches!(file.flags(), FileFlags::MachO { flags, .. } if flags.0 & SUBSECTIONS_VIA_SYMBOLS != 0);
        let origin = self.origins.len().saturating_sub(1);
        let mut symbols: HashMap<SectionIndex, Vec<(u64, SymbolIndex)>> = HashMap::new();
        for symbol in file.symbols() {
            if let Some(section) = symbol.section_index() {
                symbols
                    .entry(section)
                    .or_default()
                    .push((symbol.address(), symbol.index()));
            }
        }

        let mut places = HashMap::new();
        let mut layout: HashMap<SectionIndex, Vec<(u64, usize)>> = HashMap::new();
        let mut sections = Vec::new();
        for section in file.sections() {
            let name = section.name()?;
            if !is_loaded(&section)? {
                continue;
            }
            let (start, end) = (section.address(), section.address() + section.size());
            let own = symbols.remove(&section.index()).unwrap_or_default();
            let mut cuts = vec![start];
            if divisible {
                cuts.extend(own.iter().map(|&(address, _)| address));
            }
            if let Some(size) = constant_size(&section)? {
                cuts.extend((start..end).step_by(size));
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
                    origin,
                    ..Atom::default()
                });
            }
            for (address, index) in own {
                let (start, atom) = containing(&atoms, address)?;
                let offset = address - start;
                let place = Place { atom, offset };
                places.insert(index, place);
                let symbol = file.symbol_by_index(index)?;
                let name = symbol.name()?.to_owned();
                if symbol.is_global() {
                    self.globals.entry(name.clone()).or_default().push(place);
                }
                self.atom(atom)?.names.push(name);
            }
            if is_initializer(name) {
                self.initializers
                    .extend(atoms.iter().map(|&(_, atom)| atom));
            }
            layout.insert(section.index(), atoms);
            sections.push(section);
        }

        for section in &sections {
            self.add_edges(&file, section, &layout, &places)?;
        }
        self.add_landing_pads(&sections, &layout)?;
        Ok(())
    }

    fn add_edges(
        &mut self,
        file: &object::File<'_>,
        section: &object::Section<'_, '_>,
        layout: &HashMap<SectionIndex, Vec<(u64, usize)>>,
        places: &HashMap<SymbolIndex, Place>,
    ) -> anyhow::Result<()> {
        let atoms = layout.get(&section.index()).context("unknown section")?;
        for (offset, relocation) in section.relocations() {
            let address = section.address() + offset;
            let (start, from) = containing(atoms, address)?;
            let mut detail = format!("{:?} {}", relocation.flags(), relocation.addend());
            let target = match relocation.target() {
                RelocationTarget::Symbol(index)
                    if let Some(atoms) = constants(file, index, layout)? =>
                {
                    // The addend is the position in the section, which other constants change.
                    detail = format!("{:?}", relocation.flags());
                    let target = u64::try_from(relocation.addend())?;
                    let (start, atom) = containing(atoms, target)?;
                    let offset = target - start;
                    Target::Place(Place { atom, offset })
                }
                RelocationTarget::Symbol(index) => match places.get(&index) {
                    Some(&place) => Target::Place(place),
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
                    let (start, atom) = containing(atoms, target)?;
                    let offset = target - start;
                    Target::Place(Place { atom, offset })
                }
                RelocationTarget::Absolute | _ => {
                    bail!("unsupported relocation {relocation:?}")
                }
            };
            self.atom(from)?.edges.push(Edge {
                offset: address - start,
                detail: without_symbol_number(&detail),
                target,
            });
        }
        Ok(())
    }

    /// In ELF files, a table says where a function continues after a panic. Only the unwind info
    /// refers to it, but its name has the name of the function.
    fn add_landing_pads(
        &mut self,
        sections: &[object::Section<'_, '_>],
        layout: &HashMap<SectionIndex, Vec<(u64, usize)>>,
    ) -> anyhow::Result<()> {
        let mut tables: HashMap<&str, Vec<usize>> = HashMap::new();
        for section in sections {
            if let Some(function) = section.name()?.strip_prefix(".gcc_except_table") {
                let atoms = layout.get(&section.index()).into_iter().flatten();
                let atoms = atoms.map(|&(_, atom)| atom);
                tables.entry(function).or_default().extend(atoms);
            }
        }
        for section in sections {
            let Some(function) = section.name()?.strip_prefix(".text") else {
                continue;
            };
            // Without a section for each function, there is one table for all of them.
            let own = tables.get(function).into_iter();
            let common = tables.get("").filter(|_| !function.is_empty());
            for &table in own.chain(common).flatten() {
                for &(_, atom) in layout.get(&section.index()).into_iter().flatten() {
                    self.atom(atom)?.edges.push(Edge {
                        offset: 0,
                        detail: "landing pads".to_owned(),
                        target: Target::Place(Place {
                            atom: table,
                            offset: 0,
                        }),
                    });
                }
            }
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
                for target in self.definitions(&edge.target) {
                    referrers.entry(target.atom).or_default().push(index);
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

    fn definitions<'a>(&'a self, target: &'a Target) -> &'a [Place] {
        match target {
            Target::Place(place) => std::slice::from_ref(place),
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
                for definition in definitions {
                    hasher.update(&(number(definition.atom, &mut queue) as u64).to_le_bytes());
                    hasher.update(&definition.offset.to_le_bytes());
                    if count > 1 {
                        // Only one of them was linked, and it matters which one changed.
                        hasher.update(self.origin(definition.atom).as_bytes());
                    }
                }
                if let (Target::Name(name), []) = (&edge.target, definitions) {
                    if escapes(name) {
                        return Ok(Reach::Unknown("they can start other programs"));
                    }
                    if !self.is_known(name) {
                        return Ok(Reach::Unknown(
                            "they use code whose object file was not found",
                        ));
                    }
                    hasher.update(name.as_bytes());
                }
            }
        }
        Ok(Reach::Hash(hasher.finalize().to_hex().to_string()))
    }

    fn origin(&self, atom: usize) -> &str {
        let atom = self.atoms.get(atom);
        let origin = atom.and_then(|atom| self.origins.get(atom.origin));
        origin.map_or("", String::as_str)
    }

    /// Whether other inputs stand for the code behind an external name: the toolchain for the
    /// standard library, and the system or a versioned dependency for C.
    fn is_known(&self, name: &str) -> bool {
        // Linker-defined symbols give access to whole sections, as `linkme` does.
        if name.contains("section$") || name.contains("segment$") {
            return false;
        }
        if self.std_symbols.contains(name) || demangle(name).starts_with("__rustc::") {
            return true;
        }
        rustc_demangle::try_demangle(strip_underscore(name)).is_err()
            && self.shared.as_ref().is_none_or(|shared| {
                // The linker defines the table of addresses.
                shared.contains(name) || name == "_GLOBAL_OFFSET_TABLE_"
            })
    }
}

/// Whether a section is in memory when the program runs, except for unwind info: that refers to all
/// functions of a file.
fn is_loaded(section: &object::Section<'_, '_>) -> anyhow::Result<bool> {
    let unwind_info = ["__compact_unwind", "__eh_frame", ".eh_frame"];
    if unwind_info.contains(&section.name()?) {
        return Ok(false);
    }
    Ok(
        if let SectionFlags::Elf { sh_flags, .. } = section.flags() {
            sh_flags.0 & elf::SHF_ALLOC.0 != 0
        } else {
            section.segment_name()? != Some("__DWARF")
        },
    )
}

/// The size of the entries, if a section consists of independent constants. ELF linkers move and
/// merge them one by one, so nothing can rely on their neighbours.
fn constant_size(section: &object::Section<'_, '_>) -> anyhow::Result<Option<usize>> {
    let size = section.name()?.strip_prefix(".rodata.cst");
    let size = size.and_then(|size| size.split('.').next()?.parse().ok());
    let is_merged = matches!(section.flags(), SectionFlags::Elf { sh_flags, .. } if sh_flags.0 & elf::SHF_MERGE.0 != 0);
    Ok(size.filter(|&size| is_merged && size > 0))
}

/// The entries, if a symbol stands for a whole section of independent constants.
fn constants<'a>(
    file: &object::File<'_>,
    symbol: SymbolIndex,
    layout: &'a HashMap<SectionIndex, Vec<(u64, usize)>>,
) -> anyhow::Result<Option<&'a Vec<(u64, usize)>>> {
    let symbol = file.symbol_by_index(symbol)?;
    let Some(index) = symbol
        .section_index()
        .filter(|_| symbol.kind() == SymbolKind::Section)
    else {
        return Ok(None);
    };
    let size = constant_size(&file.section_by_index(index)?)?;
    Ok(size.and_then(|_| layout.get(&index)))
}

/// Whether a section lists functions that run before `main`.
fn is_initializer(name: &str) -> bool {
    let elf = [".init_array", ".preinit_array", ".ctors"];
    name == "__mod_init_func" || elf.iter().any(|section| name.starts_with(section))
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
