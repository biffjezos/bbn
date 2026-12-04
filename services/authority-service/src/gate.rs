//! Who may use the app: the four states of "is there an admin" and "is ADMIN_SETUP_CODE set".
//!
//! | admin | setup code | state     | guests | registration            | login           | existing tokens |
//! |-------|------------|-----------|--------|-------------------------|-----------------|-----------------|
//! | no    | no         | Closed    | no     | no                      | no              | none valid      |
//! | no    | yes        | SetupOpen | no     | only WITH the code, and  | no              | none valid      |
//! |       |            |           |        | the account becomes admin|                 |                 |
//! | yes   | yes        | Lockdown  | no     | no                      | admin only      | admin only      |
//! | yes   | no         | Open      | yes    | yes                     | yes             | all             |
//!
//! When the app has no admin, every session is revoked once (a "not before" marker plus a token-version bump for all
//! accounts), so tokens issued before cannot come back when a new admin opens the app again. The setup code must be
//! removed from the environment after the first admin exists (state Lockdown closes the app for everybody else
//! until it is).

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use mongodb::{Database, bson::doc};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Closed,
    #[serde(rename = "setup")]
    SetupOpen,
    Lockdown,
    Open,
}

impl Mode {
    pub fn of(admin_exists: bool, setup_code_set: bool) -> Self {
        match (admin_exists, setup_code_set) {
            (false, false) => Self::Closed,
            (false, true) => Self::SetupOpen,
            (true, true) => Self::Lockdown,
            (true, false) => Self::Open,
        }
    }
    pub fn allows_guest(self) -> bool {
        self == Self::Open
    }
    /// May a plain registration (no setup code) go through?
    pub fn allows_public_registration(self) -> bool {
        self == Self::Open
    }
    /// Registration of the first admin with the setup code.
    pub fn allows_admin_registration(self) -> bool {
        self == Self::SetupOpen
    }
    pub fn allows_login_start(self) -> bool {
        matches!(self, Self::Open | Self::Lockdown)
    }
    pub fn allows_login_of(self, role: &str) -> bool {
        match self {
            Self::Open => true,
            Self::Lockdown => bbn_auth::roles::is_admin(role),
            Self::Closed | Self::SetupOpen => false,
        }
    }
    /// May a token of this role be used (verify)?
    pub fn allows_token_of(self, role: &str) -> bool {
        self.allows_login_of(role)
    }
}

/// The setup code from the environment: at least 16 characters (a short code could be guessed).
pub struct SetupCode(String);

pub const MIN_SETUP_CODE_LEN: usize = 16;

impl SetupCode {
    /// `None` when unset or blank; an error when set but too short.
    pub fn parse(raw: Option<&str>) -> Result<Option<Self>, String> {
        let Some(code) = raw.map(str::trim).filter(|c| !c.is_empty()) else { return Ok(None) };
        if code.chars().count() < MIN_SETUP_CODE_LEN {
            return Err(format!("ADMIN_SETUP_CODE must have at least {MIN_SETUP_CODE_LEN} characters"));
        }
        Ok(Some(Self(code.to_string())))
    }

    /// Equal, without leaking where they differ.
    pub fn matches(&self, given: &str) -> bool {
        let (a, b) = (self.0.as_bytes(), given.trim().as_bytes());
        let mut diff = u8::from(a.len() != b.len());
        for i in 0..a.len() {
            diff |= a[i] ^ b.get(i).copied().unwrap_or(0);
        }
        diff == 0
    }
}

/// Failed setup-code attempts: after `MAX_FAILS` in `WINDOW` every attempt is refused until the window passes
/// (one counter for everybody: a distributed guesser is limited too). Per instance.
pub struct SetupAttempts {
    state: Mutex<(Instant, u32)>,
}

const MAX_FAILS: u32 = 20;
const WINDOW: Duration = Duration::from_secs(15 * 60);

impl SetupAttempts {
    pub fn new() -> Self {
        Self { state: Mutex::new((Instant::now(), 0)) }
    }
    pub fn allowed(&self) -> bool {
        let mut s = self.state.lock().unwrap();
        if s.0.elapsed() >= WINDOW {
            *s = (Instant::now(), 0);
        }
        s.1 < MAX_FAILS
    }
    pub fn failed(&self) {
        let mut s = self.state.lock().unwrap();
        if s.0.elapsed() >= WINDOW {
            *s = (Instant::now(), 0);
        }
        s.1 += 1;
    }
}

/// What the gate knows about the database, refreshed at most every few seconds.
#[derive(Clone, Copy)]
struct Snapshot {
    at: Instant,
    admin_exists: bool,
    /// Tokens issued before this moment (seconds since the epoch) are void.
    not_before: i64,
}

const REFRESH: Duration = Duration::from_secs(5);

pub struct Gate {
    pub setup_code: Option<SetupCode>,
    pub attempts: SetupAttempts,
    snapshot: Mutex<Option<Snapshot>>,
}

pub struct View {
    pub mode: Mode,
    pub not_before: i64,
}

impl Gate {
    pub fn new(setup_code: Option<SetupCode>) -> Self {
        Self { setup_code, attempts: SetupAttempts::new(), snapshot: Mutex::new(None) }
    }

    /// Forget the cached admin state (after an admin was created or removed here).
    pub fn invalidate(&self) {
        *self.snapshot.lock().unwrap() = None;
    }

    /// The current state. A database error is an error: the callers refuse (the app is closed while it is unknown).
    pub async fn view(&self, db: &Database) -> Result<View, String> {
        let cached = *self.snapshot.lock().unwrap();
        let snap = match cached {
            Some(s) if s.at.elapsed() < REFRESH => s,
            _ => {
                let s = self.refresh(db).await?;
                *self.snapshot.lock().unwrap() = Some(s);
                s
            }
        };
        Ok(View { mode: Mode::of(snap.admin_exists, self.setup_code.is_some()), not_before: snap.not_before })
    }

    async fn refresh(&self, db: &Database) -> Result<Snapshot, String> {
        let users = db.collection::<mongodb::bson::Document>("users");
        let meta = db.collection::<mongodb::bson::Document>("meta_state");
        let admin_exists = users
            .find_one(doc! { "role": bbn_auth::roles::ADMIN })
            .await
            .map_err(|e| format!("admin lookup: {e}"))?
            .is_some();
        if !admin_exists {
            revoke_all_sessions_once(db).await?;
        } else {
            // An admin exists again: the marker stays (old tokens stay void), only the flag is cleared.
            let _ = meta
                .update_one(doc! { "_id": "sessions", "noAdmin": true }, doc! { "$set": { "noAdmin": false } })
                .await;
        }
        let not_before = meta
            .find_one(doc! { "_id": "sessions" })
            .await
            .map_err(|e| format!("session marker: {e}"))?
            .and_then(|d| d.get_i64("notBefore").ok())
            .unwrap_or(0);
        Ok(Snapshot { at: Instant::now(), admin_exists, not_before })
    }
}

/// The app has no admin: void every session issued so far, ONCE per loss of the admin (a conditional write decides
/// which instance does it). Registered accounts get their token version bumped (so every path, services included,
/// refuses their old tokens); guests have no version, so the "not before" marker covers them and everybody else.
async fn revoke_all_sessions_once(db: &Database) -> Result<(), String> {
    let meta = db.collection::<mongodb::bson::Document>("meta_state");
    let now = mongodb::bson::DateTime::now().timestamp_millis() / 1000;
    let marked = meta
        .find_one_and_update(
            doc! { "_id": "sessions", "noAdmin": { "$ne": true } },
            doc! { "$set": { "noAdmin": true, "notBefore": now } },
        )
        .upsert(true)
        .await;
    match marked {
        Ok(_) => {
            // This instance made the marker: bump every account's token version.
            db.collection::<mongodb::bson::Document>("users")
                .update_many(doc! {}, doc! { "$inc": { "tokenVersion": 1_i32 } })
                .await
                .map_err(|e| format!("token version bump: {e}"))?;
            eprintln!("[authority] No admin exists: every session was revoked.");
            Ok(())
        }
        // The marker already says "no admin" (another instance, or an earlier check): nothing to do.
        Err(e) if e.to_string().contains("11000") => Ok(()),
        Err(e) => Err(format!("session marker: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Mode; 4] = [Mode::Closed, Mode::SetupOpen, Mode::Lockdown, Mode::Open];

    #[test]
    fn the_four_states() {
        assert_eq!(Mode::of(false, false), Mode::Closed);
        assert_eq!(Mode::of(false, true), Mode::SetupOpen);
        assert_eq!(Mode::of(true, true), Mode::Lockdown);
        assert_eq!(Mode::of(true, false), Mode::Open);
    }

    #[test]
    fn guests_and_public_registration_only_when_open() {
        for m in ALL {
            assert_eq!(m.allows_guest(), m == Mode::Open, "{m:?}");
            assert_eq!(m.allows_public_registration(), m == Mode::Open, "{m:?}");
        }
    }

    #[test]
    fn the_admin_registers_only_in_setup() {
        for m in ALL {
            assert_eq!(m.allows_admin_registration(), m == Mode::SetupOpen, "{m:?}");
        }
    }

    #[test]
    fn login_and_tokens_by_state_and_role() {
        for role in ["user", "venue_manager", "api-user", "guest"] {
            assert!(Mode::Open.allows_login_of(role) && Mode::Open.allows_token_of(role), "{role}");
            for m in [Mode::Closed, Mode::SetupOpen, Mode::Lockdown] {
                assert!(!m.allows_login_of(role) && !m.allows_token_of(role), "{m:?} {role}");
            }
        }
        assert!(Mode::Lockdown.allows_login_of("admin") && Mode::Lockdown.allows_token_of("admin"));
        assert!(Mode::Open.allows_login_of("admin"));
        assert!(!Mode::Closed.allows_login_of("admin") && !Mode::SetupOpen.allows_token_of("admin"));
        assert!(Mode::Open.allows_login_start() && Mode::Lockdown.allows_login_start());
        assert!(!Mode::Closed.allows_login_start() && !Mode::SetupOpen.allows_login_start());
    }

    #[test]
    fn the_setup_code_needs_length_and_matches_exactly() {
        assert!(SetupCode::parse(None).unwrap().is_none());
        assert!(SetupCode::parse(Some("   ")).unwrap().is_none());
        assert!(SetupCode::parse(Some("short")).is_err());
        let code = SetupCode::parse(Some("  correct-horse-battery-staple ")).unwrap().unwrap();
        assert!(code.matches("correct-horse-battery-staple"));
        assert!(code.matches(" correct-horse-battery-staple "), "surrounding spaces are ignored");
        for wrong in [
            "",
            "correct-horse-battery-stapl",
            "correct-horse-battery-staplf",
            "correct-horse-battery-staple!",
            "CORRECT-HORSE-BATTERY-STAPLE",
        ] {
            assert!(!code.matches(wrong), "{wrong}");
        }
    }

    #[test]
    fn too_many_wrong_codes_lock_the_attempts() {
        let a = SetupAttempts::new();
        for _ in 0..MAX_FAILS {
            assert!(a.allowed());
            a.failed();
        }
        assert!(!a.allowed(), "after {MAX_FAILS} failures nothing is accepted until the window passes");
    }
}
