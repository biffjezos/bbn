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
fn only_the_authority_service_issues_user_guest_and_socket_tokens() {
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
            for needle in ["issue_user_token(", "issue_guest_token(", "issue_ws_session_token("] {
                if text.contains(needle) {
                    offenders.push(format!("{}: {needle}", f.display()));
                }
            }
        }
    }
    assert!(checked >= 8, "found only {checked} source files: this check would pass without checking anything");
    assert!(offenders.is_empty(), "only authority-service may issue user/guest tokens:\n  {}", offenders.join("\n  "));
}

/// The shared secrets and the plain-header identity are gone: nothing in the services may bring them back.
#[test]
fn no_shared_secret_and_no_plain_identity_headers_anywhere() {
    let services = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut checked = 0;
    let mut offenders = Vec::new();
    for entry in std::fs::read_dir(&services).unwrap().flatten() {
        if !entry.path().join("src").is_dir() {
            continue;
        }
        let mut files = Vec::new();
        rust_files(&entry.path().join("src"), &mut files);
        for f in files {
            // the tests of the adapter name these things to prove they are refused
            if f.file_name().is_some_and(|n| n.to_string_lossy().starts_with("tests")) {
                continue;
            }
            checked += 1;
            let text = std::fs::read_to_string(&f).unwrap();
            for needle in [
                "JWT_SECRET",
                "SERVICE_SECRET",
                "with_hs256",
                "UserKeys",
                "ServiceKeys",
                "LEGACY_HS256",
                "IDENTITY_HEADERS",
                "\"x-auth-sub\"",
                "X-Auth-Sub",
            ] {
                if text.contains(needle) {
                    offenders.push(format!("{}: {needle}", f.display()));
                }
            }
        }
    }
    assert!(checked >= 8, "found only {checked} source files: this check would pass without checking anything");
    assert!(offenders.is_empty(), "legacy auth paths are removed:\n  {}", offenders.join("\n  "));
}

/// Services never spell a role name next to the word "role": they ask `bbn_auth::roles` (roles.rs). A new role is added
/// there and nowhere else.
#[test]
fn no_service_spells_a_role_name_outside_roles_rs() {
    const NAMES: [&str; 4] = ["admin", "user", "venue_manager", "guest"];
    let services = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut checked = 0;
    let mut offenders = Vec::new();
    for entry in std::fs::read_dir(&services).unwrap().flatten() {
        if !entry.path().join("src").is_dir() {
            continue;
        }
        let mut files = Vec::new();
        rust_files(&entry.path().join("src"), &mut files);
        for f in files {
            let fname = f.file_name().unwrap().to_string_lossy().to_string();
            // the definition itself and the adapter's own tests (they name roles to prove behaviour)
            if fname == "roles.rs" || (fname.starts_with("tests") && fname.ends_with(".rs")) {
                continue;
            }
            checked += 1;
            let text = std::fs::read_to_string(&f).unwrap();
            // test modules at the end of a file are not production code
            let code = text.split("#[cfg(test)]").next().unwrap_or("");
            for (i, line) in code.lines().enumerate() {
                let l = line.trim_start();
                if l.starts_with("//") || !l.to_ascii_lowercase().contains("role") {
                    continue;
                }
                // the account type ("user", "venue") is not a role, and a JSON key such as "admin": ... is not a role value
                if line.contains("account_type") || line.contains("accountType") {
                    continue;
                }
                let spelled = NAMES.iter().any(|n| {
                    let quoted = format!("\"{n}\"");
                    line.match_indices(&quoted).any(|(at, _)| !line[at + quoted.len()..].trim_start().starts_with(':'))
                });
                if spelled {
                    offenders.push(format!("{}:{}: {}", f.display(), i + 1, line.trim()));
                }
            }
        }
    }
    assert!(checked >= 8, "found only {checked} source files: this check would pass without checking anything");
    assert!(offenders.is_empty(), "spell roles through bbn_auth::roles, not as strings:\n  {}", offenders.join("\n  "));
}

/// "Is this account verified?" has one reading of the stored field (`verified.rs`: a DATE, not just a present
/// field). No service tests `verifiedAt` itself: no `.verified_at.is_some()`, no `contains_key("verifiedAt")`, no
/// `$exists` on it.
#[test]
fn no_service_reads_verified_at_except_through_verified_rs() {
    let needles = [
        [".verified_at.is_", "some()"].concat(),
        ["contains_key(\"verified", "At\")"].concat(),
        ["\"verified", "At\": { \"$exists"].concat(),
    ];
    let services = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut checked = 0;
    let mut offenders = Vec::new();
    for entry in std::fs::read_dir(&services).unwrap().flatten() {
        if !entry.path().join("src").is_dir() {
            continue;
        }
        let mut files = Vec::new();
        rust_files(&entry.path().join("src"), &mut files);
        for f in files {
            let fname = f.file_name().unwrap().to_string_lossy().to_string();
            if fname == "verified.rs" || (fname.starts_with("tests") && fname.ends_with(".rs")) {
                continue;
            }
            checked += 1;
            let text = std::fs::read_to_string(&f).unwrap();
            let code = text.split("#[cfg(test)]").next().unwrap_or("");
            for (i, line) in code.lines().enumerate() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                if needles.iter().any(|n| line.contains(n.as_str())) {
                    offenders.push(format!("{}:{}: {}", f.display(), i + 1, line.trim()));
                }
            }
        }
    }
    assert!(checked >= 8, "found only {checked} source files: this check would pass without checking anything");
    assert!(offenders.is_empty(), "read verifiedAt through bbn_auth::verified:\n{}", offenders.join("\n"));
}
