//! Generates an Ed25519 key pair for user tokens or for one service's service tokens (any bbn-auth signing key).
//! For a service use its name as the key id: `keygen <out-dir> gateway` (the id IS the service name).
//!
//!   cargo run -p bbn-auth --example keygen -- <out-dir> [kid]
//!
//! Writes `<out-dir>/<kid>.private.b64` (base64 PKCS#8, mode 0600: this is a SECRET) and
//! `<out-dir>/<kid>.public.b64` (base64, 32 bytes), and prints ONLY the public line
//! `kid:base64` (the format of USER_TOKEN_PUBLIC_KEYS). The private key is never printed, so
//! it cannot end up in a terminal log; feed the file to `railway variable set ... --stdin`
//! and delete it.

use std::{io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf};

use hmmly_auth_core::generate_ed25519;
use hmmly_auth_opaque::wire;

fn write_file(path: &PathBuf, text: &str, mode: u32) {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .unwrap_or_else(|e| panic!("{}: {e} (refusing to overwrite an existing key)", path.display()));
    f.write_all(text.as_bytes()).expect("write key file");
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("usage: keygen <out-dir> [kid]"));
    let kid = args.next().unwrap_or_else(|| "k1".into());
    assert!(
        !kid.is_empty() && kid.len() <= 32 && kid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "bad key id"
    );
    std::fs::create_dir_all(&dir).expect("create out dir");
    let (private, public) = generate_ed25519().expect("generate key");
    write_file(&dir.join(format!("{kid}.private.b64")), &wire::encode(private), 0o600);
    let public_b64 = wire::encode(public);
    write_file(&dir.join(format!("{kid}.public.b64")), &public_b64, 0o644);
    println!("{kid}:{public_b64}");
    eprintln!("private key written to {}/{kid}.private.b64 (not printed)", dir.display());
}
