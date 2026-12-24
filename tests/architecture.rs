use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

type Fault = Box<dyn std::error::Error>;
type Layer = (&'static str, &'static [&'static str]);

const TABLES: [(&str, &str); 3] = [
    ("dependencies", ""),
    ("dev-dependencies", "dev:"),
    ("build-dependencies", "build:"),
];

const LAYERS: [Layer; 2] = [
    (
        ".",
        &[
            "arc-swap",
            "axum",
            "dev:jsonschema",
            "dev:tokio",
            "dev:tokio-tungstenite",
            "ed25519-dalek",
            "futures-util",
            "getrandom",
            "hyper",
            "hyper-util",
            "playdqmj1-core",
            "rusqlite",
            "serde",
            "serde_json",
            "sha2",
            "time",
            "tokio",
            "tower-service",
            "tracing",
            "tracing-subscriber",
        ],
    ),
    ("fuzz", &["libfuzzer-sys", "playdqmj1-server"]),
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_owned()
}

fn dependencies(manifest: &str) -> Result<BTreeSet<String>, String> {
    let bare = |part: &str| part.trim().trim_matches(['"', '\'']).to_owned();
    let prefix = |table: &str| TABLES.iter().find(|row| row.0 == table).map(|row| row.1);
    let mut found = BTreeSet::new();
    let mut section = String::new();
    for line in manifest.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let refused = || format!("unreadable line {line:?}");
        if line.contains('\\') {
            return Err(refused());
        }
        if let Some(header) = line.strip_prefix('[') {
            let header = header.strip_suffix(']').ok_or_else(refused)?;
            let mut parts = header.rsplit('.').map(bare);
            section = parts.next().unwrap_or_default();
            if let Some(kind) = parts.next().and_then(|table| prefix(&table)) {
                found.insert(format!("{kind}{section}"));
                section.clear();
            }
            continue;
        }
        let key = bare(line.split(['=', '.']).next().unwrap_or_default());
        if let Some(kind) = prefix(&section) {
            if key.is_empty() || line.contains("package") {
                return Err(refused());
            }
            found.insert(format!("{kind}{key}"));
        } else if key == "package" || line.contains("dependencies") {
            return Err(refused());
        }
    }
    Ok(found)
}

fn declared(folder: &str) -> Result<BTreeSet<String>, Fault> {
    let manifest = root().join(folder).join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest)
        .map_err(|error| format!("{}: {error}", manifest.display()))?;
    Ok(dependencies(&text).map_err(|error| format!("{folder}: {error}"))?)
}

#[test]
fn a_dependency_is_seen_in_every_form() {
    for (manifest, name) in [
        ("[dependencies]\na = \"1\"\n", "a"),
        ("[dependencies]\na.workspace = true\n", "a"),
        ("[dependencies.a]\npath = \"../a\"\n", "a"),
        ("[ dependencies . \"a\" ]\nversion = \"1\"\n", "a"),
        ("[target.'cfg(unix)'.dependencies]\na = \"1\"\n", "a"),
        ("[target.'cfg(unix)'.dependencies.a]\npath = \"a\"\n", "a"),
        ("[dev-dependencies]\na = \"1\"\n", "dev:a"),
        ("[build-dependencies.a]\nversion = \"1\"\n", "build:a"),
    ] {
        let expected = BTreeSet::from([name.to_owned()]);
        assert_eq!(dependencies(manifest), Ok(expected), "{manifest}");
    }
    for manifest in [
        "dependencies.a = \"1\"\n",
        "[dependencies] # shared\na = \"1\"\n",
        "[target]\n'cfg(unix)' = { dependencies = { a = \"1\" } }\n",
        "[\"depend\\u0065ncies\".a]\nversion = \"1\"\n",
        "[dependencies]\nb = { package = \"a\", version = \"1\" }\n",
        "[dependencies.b]\npackage = \"a\"\n",
    ] {
        assert!(dependencies(manifest).is_err(), "{manifest}");
    }
}

#[test]
fn each_crate_declares_the_dependencies_of_its_layer() -> Result<(), Fault> {
    for (folder, expected) in LAYERS {
        let expected = expected.iter().map(|&name| name.to_owned()).collect();
        assert_eq!(declared(folder)?, expected, "{folder}");
    }
    Ok(())
}
