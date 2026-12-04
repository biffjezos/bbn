//! The page pins the verification service's public key from `<meta name="verification-keys">`. If that line breaks,
//! the check silently stops being possible (the browser refuses without a pinned key), so the line itself is tested.

use std::fs;

fn meta_line() -> String {
    let base = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/templates/base.html")).unwrap();
    base.lines()
        .find(|l| l.contains("verification-keys"))
        .expect("base.html has the verification-keys meta line")
        .to_string()
}

fn render(keys: Option<&str>) -> String {
    let mut ctx = tera::Context::new();
    ctx.insert("verification_keys", &keys);
    tera::Tera::one_off(&meta_line(), &ctx, true).unwrap()
}

#[test]
fn the_page_shows_the_pinned_key_when_it_is_configured() {
    let html = render(Some("verification:JDLCZEHfGlOgO8o3S3ItLldcl3GfoRdlVbfX8SleHlk="));
    assert!(
        html.contains(
            r#"<meta name="verification-keys" content="verification:JDLCZEHfGlOgO8o3S3ItLldcl3GfoRdlVbfX8SleHlk=">"#
        ),
        "{html}"
    );
}

#[test]
fn without_a_configured_key_there_is_no_meta_at_all() {
    assert!(!render(None).contains("verification-keys"));
}

#[test]
fn the_value_cannot_break_out_of_the_attribute() {
    let html = render(Some(r#"x"><script>alert(1)</script>"#));
    assert!(!html.contains("<script>") && !html.contains(r#"x">"#), "{html}");
}
