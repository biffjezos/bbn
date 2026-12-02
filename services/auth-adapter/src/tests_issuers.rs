//! Only the authority may issue user and guest tokens. With the Ed25519 rollout only the authority holds a signing key;
//! a second place that issued tokens would need that key too (or silently keep the shared secret alive).

use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn only_the_authority_service_issues_user_and_guest_tokens() {
    let services = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut checked = 0;
    let mut offenders = Vec::new();
    for entry in std::fs::read_dir(&services).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        // the adapter itself defines the functions; the authority is the one issuer
        if name == "auth-adapter" || name == "authority-service" || !entry.path().join("src").is_dir() {
            continue;
        }
        let mut files = Vec::new();
        rust_files(&entry.path().join("src"), &mut files);
        for f in files {
            checked += 1;
            let text = std::fs::read_to_string(&f).unwrap();
            for needle in ["issue_user_token(", "issue_guest_token("] {
                if text.contains(needle) {
                    offenders.push(format!("{}: {needle}", f.display()));
                }
            }
        }
    }
    assert!(checked >= 8, "found only {checked} source files: this check would pass without checking anything");
    assert!(offenders.is_empty(), "only authority-service may issue user/guest tokens:\n  {}", offenders.join("\n  "));
}
