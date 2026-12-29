//! Adds inputs to the shared configuration without changing the rest of the file.

use std::{fs, io, path::Path};

use anyhow::{Context as _, ensure};
use toml_edit::{Array, DocumentMut, Item, Table, Value};

/// Adds patterns to `inputs` of one task of a package. Returns how many were not there yet.
pub fn add_inputs(
    path: &Path,
    package: &str,
    task: &str,
    patterns: &[String],
) -> anyhow::Result<usize> {
    let text = match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        text => text.with_context(|| format!("cannot read {}", path.display()))?,
    };
    let (text, added) = with_inputs(&text, package, task, patterns)?;
    if added > 0 {
        fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))?;
    }
    Ok(added)
}

pub fn with_inputs(
    text: &str,
    package: &str,
    task: &str,
    patterns: &[String],
) -> anyhow::Result<(String, usize)> {
    let mut document: DocumentMut = text.parse()?;
    let mut table = document.as_table_mut() as &mut dyn toml_edit::TableLike;
    for name in ["packages", package, "tasks", task] {
        let item = table.entry(name).or_insert_with(|| {
            let mut table = Table::new();
            // Only the last one gets a header of its own.
            table.set_implicit(true);
            Item::Table(table)
        });
        table = item
            .as_table_like_mut()
            .with_context(|| format!("`{name}` is not a table"))?;
    }
    let inputs = table
        .entry("inputs")
        .or_insert_with(|| Item::Value(Value::Array(Array::new())));
    let inputs = inputs.as_array_mut().context("`inputs` is not a list")?;
    ensure!(
        inputs.iter().all(Value::is_str),
        "`inputs` must only contain text"
    );
    let mut added = 0;
    for pattern in patterns {
        if !inputs.iter().any(|input| input.as_str() == Some(pattern)) {
            let mut value = Value::from(pattern.as_str());
            value.decor_mut().set_prefix("\n    ");
            inputs.push_formatted(value);
            added += 1;
        }
    }
    if added > 0 {
        inputs.set_trailing_comma(true);
        inputs.set_trailing("\n");
    }
    Ok((document.to_string(), added))
}
