//! The ONE definition of the account roles and of what each may do.
//!
//! Services never list role names themselves: they ask these functions ("is this a registered account?", "may it use
//! the API from scripts?"). A new role is added here and nowhere else, and a test fails if a service spells a role name
//! next to the word "role" again (`tests_issuers.rs`). A role that is not known here is treated as not registered
//! (the safe side).
//!
//! A role is the KIND of account; the tier (guest, regular, premium, unrestricted) is the radius and feature level and
//! is independent of it.

pub const GUEST: &str = "guest";
pub const USER: &str = "user";
pub const ADMIN: &str = "admin";
pub const VENUE_MANAGER: &str = "venue_manager";
/// A registered account that may also use the API from scripts with a bearer token.
pub const API_USER: &str = "api-user";

/// Where a session lives: `Web` (the website's HttpOnly cookie) or `Api` (a script with a bearer token). Set when the
/// token is issued and never changed; a token whose `ch` is missing or not one of these two words is not a token (the
/// claim is a strict enum). The two words are spelled here and nowhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Web,
    Api,
}

/// The roles an account can have in the database (a guest has no account).
pub const ASSIGNABLE: [&str; 4] = [USER, ADMIN, VENUE_MANAGER, API_USER];

/// May an admin give an account this role?
pub fn is_assignable(role: &str) -> bool {
    ASSIGNABLE.contains(&role)
}

/// A registered account (revocable through the token version, may use favourites, messages, blocks).
pub fn is_registered(role: &str) -> bool {
    is_assignable(role)
}

pub fn is_guest(role: &str) -> bool {
    role == GUEST
}

pub fn is_admin(role: &str) -> bool {
    role == ADMIN
}

pub fn is_venue_manager(role: &str) -> bool {
    role == VENUE_MANAGER
}

/// A registered person with their own position and messages: user, admin, api-user (not a venue manager, who
/// manages venues).
pub fn is_individual(role: &str) -> bool {
    matches!(role, USER | ADMIN | API_USER)
}

/// Must the account have passed the live human check (`users.verifiedAt`) to use the app with this role? Only the
/// api-user role (owner decision 2026-12-03): the script API is what the check is meant to protect. Everybody else
/// is verified at registration (mode `required`), but nothing is demanded of them afterwards.
pub fn needs_verification(role: &str) -> bool {
    role == API_USER
}

/// May a request that carries its token as an `Authorization` header (a script) go on? Only for the api-user role.
pub fn may_use_script_api(role: &str) -> bool {
    role == API_USER
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_channel_is_a_strict_two_word_enum() {
        assert_eq!(serde_json::to_string(&Channel::Web).unwrap(), "\"web\"");
        assert_eq!(serde_json::to_string(&Channel::Api).unwrap(), "\"api\"");
        for ok in ["web", "api"] {
            assert!(serde_json::from_str::<Channel>(&format!("\"{ok}\"")).is_ok());
        }
        for bad in ["\"API\"", "\"Web\"", "\"\"", "\"script\"", "\"web \"", "null", "1", "true"] {
            assert!(serde_json::from_str::<Channel>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_the_api_user_role_must_be_verified() {
        assert!(needs_verification(API_USER));
        for r in [USER, ADMIN, VENUE_MANAGER, GUEST, "", "API-USER", "api_user"] {
            assert!(!needs_verification(r), "{r}");
        }
    }

    #[test]
    fn what_each_role_is() {
        // role: registered, admin, venue manager, individual, script api
        let table = [
            (GUEST, false, false, false, false, false),
            (USER, true, false, false, true, false),
            (ADMIN, true, true, false, true, false),
            (VENUE_MANAGER, true, false, true, false, false),
            (API_USER, true, false, false, true, true),
        ];
        for (r, reg, adm, vm, ind, api) in table {
            assert_eq!(
                (is_registered(r), is_admin(r), is_venue_manager(r), is_individual(r), may_use_script_api(r)),
                (reg, adm, vm, ind, api),
                "{r}"
            );
        }
        assert_eq!(is_guest(GUEST), true);
        assert!(!is_guest(USER));
    }

    #[test]
    fn unknown_roles_are_nothing() {
        for r in ["", "API-USER", "api_user", "Admin", "root", "superuser", "user "] {
            assert!(
                !is_registered(r) && !is_assignable(r) && !is_admin(r) && !is_individual(r) && !may_use_script_api(r),
                "{r:?}"
            );
        }
    }

    #[test]
    fn a_guest_is_never_assignable() {
        assert!(!is_assignable(GUEST));
    }
}
