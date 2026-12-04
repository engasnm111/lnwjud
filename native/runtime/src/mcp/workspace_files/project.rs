use std::{collections::BTreeSet, path::Path};

use serde_json::{Map, Value, json};

use super::read_file;
use crate::{
    Result, RuntimeError,
    files::{WorkspaceFiles, read_io_error},
};

const MANIFESTS: &[(&str, &[&str])] = &[
    ("node", &["package.json"]),
    (
        "python",
        &["pyproject.toml", "requirements.txt", "setup.py"],
    ),
    ("rust", &["Cargo.toml"]),
    ("go", &["go.mod"]),
    ("php", &["composer.json"]),
    ("java", &["pom.xml", "build.gradle", "build.gradle.kts"]),
];
const CONFIG_FILES: &[&str] = &[
    "tsconfig.json",
    "vite.config.ts",
    "vite.config.js",
    "vite.config.mts",
    "vite.config.mjs",
    "vitest.config.ts",
    "vitest.config.js",
    "eslint.config.js",
    "eslint.config.mjs",
    "webpack.config.js",
    "next.config.js",
    "next.config.mjs",
    "biome.json",
    "pytest.ini",
    "tox.ini",
    "ruff.toml",
];
const LOCKS: &[(&str, &str)] = &[
    ("pnpm-lock.yaml", "pnpm"),
    ("package-lock.json", "npm"),
    ("yarn.lock", "yarn"),
    ("bun.lockb", "bun"),
    ("bun.lock", "bun"),
];

pub(super) fn detect(files: &WorkspaceFiles) -> Result<Value> {
    let mut root_files = BTreeSet::new();
    for (count, entry) in files
        .directory()
        .read_dir(".")
        .map_err(read_io_error)?
        .enumerate()
    {
        if count == 8_000 {
            return Err(RuntimeError::Limit(
                "Project inventory exceeds the detection limit".to_owned(),
            ));
        }
        let entry = entry.map_err(read_io_error)?;
        if entry.file_type().map_err(read_io_error)?.is_file()
            && let Ok(name) = entry.file_name().into_string()
        {
            root_files.insert(name);
        }
    }
    let mut platforms = Vec::new();
    let mut manifests = BTreeSet::new();
    for (platform, names) in MANIFESTS {
        let discovered: Vec<_> = names
            .iter()
            .copied()
            .filter(|name| root_files.contains(*name))
            .collect();
        if !discovered.is_empty() {
            manifests.extend(discovered);
            platforms.push(*platform);
        }
    }
    let dotnet: Vec<_> = root_files
        .iter()
        .filter(|name| name.ends_with(".sln") || name.ends_with(".csproj"))
        .map(String::as_str)
        .collect();
    if !dotnet.is_empty() {
        manifests.extend(dotnet);
        platforms.push("dotnet");
    }
    let kind = platforms.first().copied().unwrap_or("unknown");
    let config_files: BTreeSet<_> = CONFIG_FILES
        .iter()
        .copied()
        .filter(|name| exists(files, name))
        .collect();
    let confidence = if manifests.is_empty() {
        if config_files.is_empty() {
            "none"
        } else {
            "weak"
        }
    } else if manifests.len() == 1 && manifests.contains("requirements.txt") {
        "medium"
    } else {
        "strong"
    };
    let mut frameworks = BTreeSet::new();
    let mut package_manager = "unknown";
    let mut scripts = Map::new();
    if root_files.contains("package.json") {
        let raw = read_file(files, "package.json", None, None)?;
        let package: Map<String, Value> =
            serde_json::from_str(&raw.content).map_err(|_| invalid_package())?;
        let dependencies = manifest_fields(&package)?;
        scripts = package
            .get("scripts")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        package_manager = LOCKS
            .iter()
            .find_map(|(filename, manager)| exists(files, filename).then_some(*manager))
            .unwrap_or("npm");
        if dependencies.contains("react") || dependencies.contains("react-dom") {
            frameworks.insert("react");
        }
        if dependencies.contains("typescript") || config_files.contains("tsconfig.json") {
            frameworks.insert("typescript");
        }
        if dependencies.contains("vite") || config_files.contains("vite.config.ts") {
            frameworks.insert("vite");
        }
    }

    Ok(json!({
        "rootPath": files.workspace().real_root_path, "kind": kind, "packageManager": package_manager,
        "frameworks": frameworks, "scripts": scripts, "configFiles": config_files, "confidence": confidence,
        "detectedFiles": manifests, "platforms": platforms,
        "suggestedCommands": suggested(kind, &scripts, &manifests),
    }))
}

fn exists(files: &WorkspaceFiles, path: &str) -> bool {
    files.canonical_read_path(Path::new(path)).is_ok()
}

fn manifest_fields(package: &Map<String, Value>) -> Result<BTreeSet<&str>> {
    let mut dependencies = BTreeSet::new();
    for key in [
        "scripts",
        "dependencies",
        "devDependencies",
        "peerDependencies",
    ] {
        let Some(value) = package.get(key) else {
            continue;
        };
        let fields = value.as_object().ok_or_else(invalid_package)?;
        if fields.values().any(|value| !value.is_string()) {
            return Err(invalid_package());
        }
        if key != "scripts" {
            dependencies.extend(fields.keys().map(String::as_str));
        }
    }
    Ok(dependencies)
}

fn suggested(kind: &str, scripts: &Map<String, Value>, manifests: &BTreeSet<&str>) -> Value {
    match kind {
        "node" => Value::Object(
            ["dev", "test", "lint", "typecheck", "build"]
                .into_iter()
                .filter_map(|key| {
                    scripts
                        .get(key)
                        .map(|value| (key.to_owned(), value.clone()))
                })
                .collect(),
        ),
        "rust" => json!({"test": "cargo test", "typecheck": "cargo check", "build": "cargo build"}),
        "go" => json!({"test": "go test ./...", "build": "go build ./..."}),
        "java" if manifests.contains("pom.xml") => {
            json!({"test": "mvn test", "build": "mvn package"})
        }
        "java" => json!({"test": "gradle test", "build": "gradle build"}),
        "dotnet" => json!({"test": "dotnet test", "build": "dotnet build"}),
        _ => json!({}),
    }
}

fn invalid_package() -> RuntimeError {
    RuntimeError::Input("package.json has an invalid project metadata shape".to_owned())
}
