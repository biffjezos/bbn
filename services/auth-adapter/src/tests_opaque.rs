//! Interoperability with what is already deployed.
//!
//! The "old" side below is a copy of bbn's previous OPAQUE code, written directly against
//! `opaque-ke` (the former browser client `opaque-client-wasm`, since replaced by the library's WASM client, and the old server flows in
//! authority-service / users-service). The "new" side is the hmmly-auth server. Records and
//! messages must be interchangeable in both directions, otherwise existing accounts break.

use hmmly_auth_opaque::{
    Credential, CredentialStore, Identifier, Lockouts, MemoryAttempts, MemorySessions, OpaqueServer, wire,
};
use opaque_ke::{
    ClientLogin, ClientLoginFinishParameters, ClientRegistration, ClientRegistrationFinishParameters,
    CredentialFinalization, CredentialRequest, CredentialResponse, RegistrationRequest, RegistrationResponse,
    RegistrationUpload, ServerLogin, ServerLoginParameters, ServerRegistration, ServerSetup, ciphersuite::CipherSuite,
};

// ── The old cipher suite, verbatim ────────────────────────────────────────────

struct OldCs;
impl CipherSuite for OldCs {
    type OprfCs = opaque_ke::Ristretto255;
    type KeyExchange = opaque_ke::TripleDh<opaque_ke::Ristretto255, sha2::Sha512>;
    type Ksf = opaque_ke::argon2::Argon2<'static>;
}

fn rng() -> opaque_ke::rand::rngs::OsRng {
    opaque_ke::rand::rngs::OsRng
}

// ── Old browser client (former opaque-client-wasm crate), as plain Rust ────────────────────

struct OldClientReg(ClientRegistration<OldCs>);
struct OldClientLogin(ClientLogin<OldCs>);

fn old_register_start(password: &[u8]) -> (OldClientReg, String) {
    let r = ClientRegistration::<OldCs>::start(&mut rng(), password).unwrap();
    (OldClientReg(r.state), wire::encode(r.message.serialize()))
}

fn old_register_finish(state: OldClientReg, password: &[u8], server_response: &str) -> String {
    let resp = RegistrationResponse::<OldCs>::deserialize(&wire::decode(server_response).unwrap()).unwrap();
    let r = state.0.finish(&mut rng(), password, resp, ClientRegistrationFinishParameters::default()).unwrap();
    wire::encode(r.message.serialize())
}

fn old_login_start(password: &[u8]) -> (OldClientLogin, String) {
    let r = ClientLogin::<OldCs>::start(&mut rng(), password).unwrap();
    (OldClientLogin(r.state), wire::encode(r.message.serialize()))
}

/// `Err` when the password is wrong, exactly where the old client threw "Incorrect password.".
fn old_login_finish(state: OldClientLogin, password: &[u8], server_response: &str) -> Result<(String, Vec<u8>), ()> {
    let resp = CredentialResponse::<OldCs>::deserialize(&wire::decode(server_response).unwrap()).unwrap();
    let r = state.0.finish(&mut rng(), password, resp, ClientLoginFinishParameters::default()).map_err(|_| ())?;
    Ok((wire::encode(r.message.serialize()), r.export_key.to_vec()))
}

// ── Old server flows (authority-service / users-service), as plain functions ──

fn old_server_register(
    setup: &ServerSetup<OldCs>,
    identifier: &[u8],
    request: &str,
    upload: impl FnOnce(&str) -> String,
) -> Vec<u8> {
    let req = RegistrationRequest::<OldCs>::deserialize(&wire::decode(request).unwrap()).unwrap();
    let started = ServerRegistration::<OldCs>::start(setup, req, identifier).unwrap();
    let up = upload(&wire::encode(started.message.serialize()));
    let upload = RegistrationUpload::<OldCs>::deserialize(&wire::decode(&up).unwrap()).unwrap();
    ServerRegistration::<OldCs>::finish(upload).serialize().to_vec()
}

fn old_server_login(
    setup: &ServerSetup<OldCs>,
    identifier: &[u8],
    record: &[u8],
    request: &str,
    finalize: impl FnOnce(&str) -> String,
) -> bool {
    let rec = ServerRegistration::<OldCs>::deserialize(record).unwrap();
    let req = CredentialRequest::<OldCs>::deserialize(&wire::decode(request).unwrap()).unwrap();
    let started =
        ServerLogin::<OldCs>::start(&mut rng(), setup, Some(rec), req, identifier, ServerLoginParameters::default())
            .unwrap();
    let fin = finalize(&wire::encode(started.message.serialize()));
    let fin = CredentialFinalization::<OldCs>::deserialize(&wire::decode(&fin).unwrap()).unwrap();
    started.state.finish(fin, ServerLoginParameters::default()).is_ok()
}

// ── New side: hmmly-auth over an in-memory credential store ───────────────────

struct OneAccount {
    credential: std::sync::Mutex<Credential>,
}

impl CredentialStore for OneAccount {
    async fn by_identifier(&self, id: &Identifier) -> Result<Option<Credential>, crate::AuthError> {
        let c = self.credential.lock().unwrap().clone();
        Ok((c.identifier == *id).then_some(c))
    }
    async fn by_account(&self, account: &str) -> Result<Option<Credential>, crate::AuthError> {
        let c = self.credential.lock().unwrap().clone();
        Ok((c.account == account).then_some(c))
    }
}

type NewServer = OpaqueServer<OneAccount, MemorySessions, MemoryAttempts>;

fn new_server(setup: &[u8], credential: Credential) -> NewServer {
    OpaqueServer::new(
        setup,
        OneAccount { credential: std::sync::Mutex::new(credential) },
        MemorySessions::default(),
        MemoryAttempts::default(),
        Lockouts::default(),
    )
    .unwrap()
}

const ACCOUNT: &str = "65f000000000000000000001";
const PREHASH_ID: &str = "0f3a9c1d2b7e48a6b5c4d3e2f1a09b8c7d6e5f4a3b2c1d0e9f8a7b6c5d4e3f2a"; // a stored emailHash, hex

fn identifier() -> Identifier {
    Identifier::from_stored(PREHASH_ID.as_bytes())
}

#[tokio::test]
async fn old_records_log_in_through_the_library_and_back() {
    let setup_b64 = crate::new_opaque_setup_b64();
    let setup_bytes = wire::decode(&setup_b64).unwrap();
    let old_setup = ServerSetup::<OldCs>::deserialize(&setup_bytes).unwrap();
    let id = identifier();
    let pw = b"correct horse battery staple";

    // 1. An account registered by the OLD server + OLD client.
    let (reg, request) = old_register_start(pw);
    let record =
        old_server_register(&old_setup, id.as_bytes(), &request, |response| old_register_finish(reg, pw, response));

    // 2. It logs in through the NEW server with the OLD client.
    let server = new_server(
        &setup_bytes,
        Credential { account: ACCOUNT.into(), identifier: id.clone(), record: record.clone() },
    );
    let (login, request) = old_login_start(pw);
    let challenge = server.login_start(&id, &request).await.unwrap();
    let (finalization, export_old) =
        old_login_finish(login, pw, &challenge.response).expect("old client accepts the new server");
    assert_eq!(server.login_finish(&challenge.state_token, &finalization).await.unwrap(), ACCOUNT);

    // 3. A wrong password fails on the client (as the old UI expects) and cannot be forced on the server.
    let (login, request) = old_login_start(b"wrong");
    let challenge = server.login_start(&id, &request).await.unwrap();
    assert!(old_login_finish(login, b"wrong", &challenge.response).is_err());

    // 4. The one-time state token cannot be replayed.
    let (login, request) = old_login_start(pw);
    let challenge = server.login_start(&id, &request).await.unwrap();
    let (finalization, export_new) = old_login_finish(login, pw, &challenge.response).unwrap();
    assert!(server.login_finish(&challenge.state_token, &finalization).await.is_ok());
    assert_eq!(
        server.login_finish(&challenge.state_token, &finalization).await,
        Err(crate::AuthError::LoginSessionExpired)
    );
    // the export key (it decrypts the user's key blob) is the same on every login
    assert_eq!(export_old, export_new);

    // 5. An unknown identifier is answered like a known one (no account enumeration) and never logs in.
    let unknown =
        Identifier::from_stored(b"ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff".as_slice());
    let (login, request) = old_login_start(pw);
    let challenge = server.login_start(&unknown, &request).await.unwrap();
    let outcome = old_login_finish(login, pw, &challenge.response);
    match outcome {
        Err(()) => {}
        Ok((fin, _)) => assert!(server.login_finish(&challenge.state_token, &fin).await.is_err()),
    }

    // 6. Records created by the NEW server work with the OLD server code.
    let (reg, request) = old_register_start(pw);
    let response = server.register_start(&id, &request).unwrap();
    let upload = old_register_finish(reg, pw, &response);
    let new_record = server.register_finish(&upload).unwrap();
    let (login, request) = old_login_start(pw);
    let mut login = Some(login);
    let verified = old_server_login(&old_setup, id.as_bytes(), &new_record, &request, |response| {
        old_login_finish(login.take().unwrap(), pw, response).expect("password matches").0
    });
    assert!(verified, "the old server verifies a record written by the library");
}

#[tokio::test]
async fn password_change_on_an_old_record() {
    let setup_b64 = crate::new_opaque_setup_b64();
    let setup_bytes = wire::decode(&setup_b64).unwrap();
    let old_setup = ServerSetup::<OldCs>::deserialize(&setup_bytes).unwrap();
    let id = identifier();
    let (old_pw, new_pw) = (b"old password".as_slice(), b"new password!".as_slice());

    let (reg, request) = old_register_start(old_pw);
    let record = old_server_register(&old_setup, id.as_bytes(), &request, |r| old_register_finish(reg, old_pw, r));
    let server = new_server(&setup_bytes, Credential { account: ACCOUNT.into(), identifier: id.clone(), record });

    // a wrong CURRENT password is refused and the record is not touched
    let (login, cred_request) = old_login_start(b"not my password");
    let (reg, reg_request) = old_register_start(new_pw);
    let challenge = server.change_password_start(ACCOUNT, &cred_request, &reg_request).await.unwrap();
    assert!(old_login_finish(login, b"not my password", &challenge.credential_response).is_err());

    // the right current password changes it
    let (login, cred_request) = old_login_start(old_pw);
    let (reg2, reg_request) = old_register_start(new_pw);
    let challenge = server.change_password_start(ACCOUNT, &cred_request, &reg_request).await.unwrap();
    let (finalization, _) = old_login_finish(login, old_pw, &challenge.credential_response).unwrap();
    let upload = old_register_finish(reg2, new_pw, &challenge.registration_response);

    // the state belongs to the account: another account cannot finish it
    assert_eq!(
        server.change_password_finish("65f0000000000000000000ff", &challenge.state_token, &finalization, &upload).await,
        Err(crate::AuthError::LoginSessionExpired)
    );
    // ... and a refused attempt consumed it, so start again
    let (login, cred_request) = old_login_start(old_pw);
    let (reg3, reg_request) = old_register_start(new_pw);
    let challenge = server.change_password_start(ACCOUNT, &cred_request, &reg_request).await.unwrap();
    let (finalization, _) = old_login_finish(login, old_pw, &challenge.credential_response).unwrap();
    let upload = old_register_finish(reg3, new_pw, &challenge.registration_response);
    let new_record =
        server.change_password_finish(ACCOUNT, &challenge.state_token, &finalization, &upload).await.unwrap();
    drop(reg);

    // the new record accepts the new password and rejects the old one
    let after =
        new_server(&setup_bytes, Credential { account: ACCOUNT.into(), identifier: id.clone(), record: new_record });
    let (login, request) = old_login_start(new_pw);
    let challenge = after.login_start(&id, &request).await.unwrap();
    let (fin, _) = old_login_finish(login, new_pw, &challenge.response).unwrap();
    assert_eq!(after.login_finish(&challenge.state_token, &fin).await.unwrap(), ACCOUNT);
    let (login, request) = old_login_start(old_pw);
    let challenge = after.login_start(&id, &request).await.unwrap();
    assert!(old_login_finish(login, old_pw, &challenge.response).is_err());
}

#[tokio::test]
async fn password_change_locks_out_after_five_failed_proofs() {
    let setup_bytes = wire::decode(&crate::new_opaque_setup_b64()).unwrap();
    let old_setup = ServerSetup::<OldCs>::deserialize(&setup_bytes).unwrap();
    let id = identifier();
    let pw = b"the password";
    let (reg, request) = old_register_start(pw);
    let record = old_server_register(&old_setup, id.as_bytes(), &request, |r| old_register_finish(reg, pw, r));
    let server = new_server(&setup_bytes, Credential { account: ACCOUNT.into(), identifier: id, record });

    // A failed proof: a finalization that is well-formed but belongs to ANOTHER exchange
    // (so it does not verify against this state).
    async fn failed_attempt(server: &NewServer, pw: &[u8]) -> Result<Vec<u8>, crate::AuthError> {
        let (_, reg_request) = old_register_start(b"new password");
        let (_, cred_a) = old_login_start(pw);
        let victim = server.change_password_start(ACCOUNT, &cred_a, &reg_request).await?;
        let (login_b, cred_b) = old_login_start(pw);
        let other = server.change_password_start(ACCOUNT, &cred_b, &reg_request).await?;
        let (fin_b, _) = old_login_finish(login_b, pw, &other.credential_response).unwrap();
        let (reg_c, req_c) = old_register_start(b"new password");
        let started = server.change_password_start(ACCOUNT, &cred_b, &req_c).await?;
        let upload = old_register_finish(reg_c, b"new password", &started.registration_response);
        server.change_password_finish(ACCOUNT, &victim.state_token, &fin_b, &upload).await
    }

    for attempt in 1..=5 {
        let outcome = failed_attempt(&server, pw).await;
        assert_eq!(outcome, Err(crate::AuthError::InvalidCurrentPassword), "attempt {attempt} is a failed proof");
    }
    // the sixth start is refused before any work is done
    let (_, cred) = old_login_start(pw);
    let (_, reg_request) = old_register_start(b"new password");
    assert_eq!(
        server.change_password_start(ACCOUNT, &cred, &reg_request).await.map(|_| ()),
        Err(crate::AuthError::LockedOut)
    );
}
