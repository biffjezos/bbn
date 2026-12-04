//! Guard: every service image can build. A Dockerfile builds one crate of the workspace and has to supply the manifest
//! of every OTHER member too (as a stub), otherwise cargo cannot load the workspace and that image fails at deploy
//! time. Adding a service crate without touching the Dockerfiles used to be invisible until Railway built it.

use std::{fs, path::PathBuf};

fn services_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn workspace_members() -> Vec<String> {
    let manifest = fs::read_to_string(services_dir().join("Cargo.toml")).unwrap();
    let value: toml::Value = toml::from_str(&manifest).unwrap();
    value["workspace"]["members"].as_array().unwrap().iter().map(|m| m.as_str().unwrap().to_string()).collect()
}

#[test]
fn every_dockerfile_supplies_every_workspace_member() {
    let members = workspace_members();
    assert!(members.len() >= 10, "{members:?}");
    let mut checked = 0;
    for entry in fs::read_dir(services_dir()).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if !name.starts_with("Dockerfile.") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        for member in &members {
            let copied = text.lines().any(|l| {
                let mut parts = l.split_whitespace();
                parts.next() == Some("COPY")
                    && parts.any(|p| p == format!("services/{member}") || p == format!("services/{member}/Cargo.toml"))
            });
            assert!(
                copied,
                "{name} does not copy services/{member} (the whole directory, or its Cargo.toml as a stub): the image would not build"
            );
        }
        checked += 1;
    }
    assert!(checked >= 9, "expected one Dockerfile per service, found {checked}");
}

#[test]
fn the_verification_image_ships_its_models_inside_the_binary_only() {
    let text = fs::read_to_string(services_dir().join("Dockerfile.verification")).unwrap();
    assert!(
        text.contains("COPY services/verification-service ./verification-service"),
        "the models are compiled in from this directory"
    );
    assert!(
        !text.to_lowercase().contains("curl") && !text.to_lowercase().contains("wget"),
        "nothing is downloaded at build or run time"
    );
}
