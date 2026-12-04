//! How the live human check is used (ONE definition for every service that interprets it). The owner sets it with the
//! env variable `VERIFICATION_MODE` on the verification service, which is the one place that knows it; the gateway asks for it (`GET /verify/mode`), keeps it in memory and
//! refreshes it every minute, so nothing looks it up per registration.
//!
//!   required   a person must pass the check to register (the default)
//!   later      registering needs no check; the person verifies afterwards from their own profile page
//!   off        nobody is asked

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerificationMode {
    Off,
    Required,
    Later,
}

impl VerificationMode {
    /// For the env variable: `None` (not set) means `required`. Anything else must be exactly one of the three words
    /// (any case, spaces around ignored): a typo stops the service with a clear message instead of silently turning
    /// the check off, or on.
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") => Ok(Self::Required),
            Some(w) => Self::from_word(w)
                .ok_or_else(|| format!("VERIFICATION_MODE must be required, later or off (got '{w}')")),
        }
    }

    pub fn from_env() -> Result<Self, String> {
        Self::parse(std::env::var("VERIFICATION_MODE").ok().as_deref())
    }

    /// The wire form between the services and to the page: exactly one of the three lowercase words.
    pub fn from_word(word: &str) -> Option<Self> {
        match word {
            "required" => Some(Self::Required),
            "later" => Some(Self::Later),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// The word the other services and the page use.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Required => "required",
            Self::Later => "later",
        }
    }

    /// Does a registration need a pass from the check? Fail closed: only the exact words `off` and `later` say no;
    /// a missing, unknown, padded or differently-cased value counts as `required`.
    pub fn registration_needs_pass(word: Option<&str>) -> bool {
        !matches!(word.and_then(Self::from_word), Some(Self::Off) | Some(Self::Later))
    }
}

#[cfg(test)]
mod tests {
    use super::VerificationMode as Mode;

    #[test]
    fn the_three_words_and_the_default() {
        assert_eq!(Mode::parse(None), Ok(Mode::Required), "not set: required");
        assert_eq!(Mode::parse(Some("")), Ok(Mode::Required));
        assert_eq!(Mode::parse(Some("required")), Ok(Mode::Required));
        assert_eq!(Mode::parse(Some("later")), Ok(Mode::Later));
        assert_eq!(Mode::parse(Some("off")), Ok(Mode::Off));
        assert_eq!(Mode::parse(Some("  OFF ")), Ok(Mode::Off), "case and spaces do not matter");
    }

    #[test]
    fn a_typo_stops_the_service_and_never_switches_the_check_off_or_on() {
        for bad in ["on", "true", "0", "1", "2", "of", "requiered", "post", "none", "yes", "mandatory"] {
            assert!(Mode::parse(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_names_are_the_ones_the_page_knows() {
        assert_eq!((Mode::Off.name(), Mode::Required.name(), Mode::Later.name()), ("off", "required", "later"));
        for m in [Mode::Off, Mode::Required, Mode::Later] {
            assert_eq!(Mode::parse(Some(m.name())), Ok(m), "name and parse agree");
        }
    }

    #[test]
    fn registration_needs_a_pass_unless_the_exact_word_says_otherwise() {
        assert!(!Mode::registration_needs_pass(Some("off")));
        assert!(!Mode::registration_needs_pass(Some("later")));
        for m in
            [None, Some("required"), Some(""), Some("OFF"), Some("Later"), Some("off "), Some("none"), Some("false")]
        {
            assert!(Mode::registration_needs_pass(m), "{m:?} must require the pass");
        }
    }
}
