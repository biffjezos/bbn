//! Makes REAL attestation tokens (valid and deliberately wrong ones) for the browser test of the key proof check
//! (scripts/browser-tests/verify_proof_test.js). Prints one JSON object on stdout. The private keys are made in this
//! process, never printed, and gone when it ends: nothing here is a secret and nothing is committed.
//!
//!   cargo run -q -p bbn-auth --example attest_fixture

use std::time::Duration;

use bbn_auth::PassExt;
use hmmly_auth_core::{Attestation, AttestationSigner, generate_ed25519};
use hmmly_auth_opaque::wire;
use hmmly_verification_core::attest::KeyProofExt;
use serde_json::json;

const SESSION: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90";
const OTHER_SESSION: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f0";

fn main() {
    let (private, public) = generate_ed25519().expect("key");
    let (stranger_private, _) = generate_ed25519().expect("key");
    let signer = AttestationSigner::ed25519(&private, "verification").unwrap();
    let stranger = AttestationSigner::ed25519(&stranger_private, "verification").unwrap();

    // A real-looking key text: 65 bytes starting with 0x04, standard base64 (what the service answers with).
    let key = |fill: u8| {
        let mut k = vec![fill; 65];
        k[0] = 0x04;
        wire::encode(k)
    };
    let (pk, other_pk) = (key(7), key(9));

    let proof = |signer: &AttestationSigner, session: &str, challenge: &str, pk: &str, aud: &str, ttl: u64| {
        let a = Attestation::new(
            "verification",
            session,
            aud,
            Duration::from_secs(ttl),
            KeyProofExt { challenge: challenge.into(), pk: pk.into() },
        )
        .unwrap();
        signer.issue(&a).unwrap()
    };
    let pass = {
        let a = Attestation::new(
            "verification",
            SESSION,
            "authority",
            Duration::from_secs(300),
            PassExt { challenge: "blink".into(), hs: None },
        )
        .unwrap();
        signer.issue(&a).unwrap()
    };

    println!(
        "{}",
        json!({
            "publicKeys": format!("verification:{}", wire::encode(public)),
            "sessionId": SESSION,
            "challenge": "blink",
            "publicKey": pk,
            "otherPublicKey": other_pk,
            "tokens": {
                "valid": proof(&signer, SESSION, "blink", &pk, "browser", 150),
                "otherSession": proof(&signer, OTHER_SESSION, "blink", &pk, "browser", 150),
                "otherChallenge": proof(&signer, SESSION, "both_palms", &pk, "browser", 150),
                "otherKey": proof(&signer, SESSION, "blink", &other_pk, "browser", 150),
                "forAuthority": proof(&signer, SESSION, "blink", &pk, "authority", 150),
                "pass": pass,
                "strangerSigned": proof(&stranger, SESSION, "blink", &pk, "browser", 150),
            }
        })
    );
}
