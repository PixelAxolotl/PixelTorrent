use pixeltorrent::library::{plan_destination, sanitize_component};
use pixeltorrent::library::{render_relative_path, OrganizeMode, PlannedDestination, TemplateVars};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

fn vars() -> TemplateVars {
    TemplateVars {
        series: Some("My Show".to_owned()),
        season: Some(1),
        episode: Some(2),
        absolute_episode: Some(14),
        title: Some("Pilot".to_owned()),
        resolution: Some("1080p".to_owned()),
        source: Some("WEB-DL".to_owned()),
        group: Some("Group".to_owned()),
        ext: Some("mkv".to_owned()),
    }
}

#[test]
fn default_template_renders() {
    let rel = render_relative_path(pixeltorrent::library::DEFAULT_TEMPLATE, &vars()).unwrap();
    assert_eq!(rel, PathBuf::from("My Show/Season 01/My Show - S01E02.mkv"));
}

#[test]
fn custom_template_and_zero_pad() {
    let rel = render_relative_path(
        "{series}/S{season}E{episode:03} [{resolution} {source}] [{group}] - {title}.{ext}",
        &vars(),
    )
    .unwrap();
    assert_eq!(
        rel,
        PathBuf::from("My Show/S1E002 [1080p WEB-DL] [Group] - Pilot.mkv")
    );
    let abs = render_relative_path("{absolute_episode:03}.{ext}", &vars()).unwrap();
    assert_eq!(abs, PathBuf::from("014.mkv"));
}

#[test]
fn unknown_placeholder_errors() {
    let err = render_relative_path("{series}/{nope}.{ext}", &vars()).unwrap_err();
    assert!(matches!(
        err,
        pixeltorrent::library::LibraryError::UnknownPlaceholder(_)
    ));
}

#[test]
fn malformed_braces_error() {
    for bad in [
        "{series",
        "series}",
        "{}",
        "{season:}",
        "{season:0x}",
        "{a b}",
    ] {
        assert!(render_relative_path(bad, &vars()).is_err(), "{bad}");
    }
}

#[test]
fn missing_value_errors() {
    let mut v = vars();
    v.episode = None;
    let err = render_relative_path("{series} - S{season:02}E{episode:02}.{ext}", &v).unwrap_err();
    assert!(matches!(
        err,
        pixeltorrent::library::LibraryError::MissingValue(_)
    ));
    let mut v = vars();
    v.ext = None;
    assert!(render_relative_path("{series}.{ext}", &v).is_err());
}

#[test]
fn traversal_and_absolute_rejected_or_neutralized() {
    // Absolute template is rejected.
    assert!(render_relative_path("/abs/{series}.{ext}", &vars()).is_err());
    // `..` components never survive as parent refs.
    let rel = render_relative_path("{series}/../evil.{ext}", &vars()).unwrap();
    assert!(!rel
        .components()
        .any(|c| c == std::path::Component::ParentDir));
    assert!(!rel.to_string_lossy().contains(".."));
    // Values containing separators/traversal stay one safe component.
    let mut v = vars();
    v.series = Some("../evil".to_owned());
    let rel = render_relative_path("{series}.{ext}", &v).unwrap();
    assert_eq!(rel.components().count(), 1);
    assert!(!rel
        .components()
        .any(|c| c == std::path::Component::ParentDir));
    // plan_destination rejects non-relative input outright.
    let err = plan_destination(
        Path::new("C:/src/a.mkv"),
        Path::new("C:/lib"),
        Path::new("../evil.mkv"),
        OrganizeMode::Move,
        |_| false,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        pixeltorrent::library::LibraryError::UnsafePath(_)
    ));
}

#[test]
fn reserved_names_and_invalid_chars_sanitized() {
    assert_eq!(sanitize_component("CON"), "_CON");
    assert_eq!(sanitize_component("aux.txt"), "_aux.txt");
    assert_eq!(sanitize_component("COM1"), "_COM1");
    assert_eq!(
        sanitize_component("a<b>c:d\"e/f\\g|h?i*j"),
        "a_b_c_d_e_f_g_h_i_j"
    );
    assert_eq!(sanitize_component("trailing...   "), "trailing");
    assert_eq!(sanitize_component(".."), "_");
    assert_eq!(sanitize_component(""), "_");
}

#[test]
fn plan_no_collision() {
    let plan: PlannedDestination = plan_destination(
        Path::new("C:/src/a.mkv"),
        Path::new("C:/lib"),
        Path::new("Show/a.mkv"),
        OrganizeMode::Move,
        |_| false,
    )
    .unwrap();
    assert_eq!(plan.destination, PathBuf::from("C:/lib/Show/a.mkv"));
    assert_eq!(plan.mode, OrganizeMode::Move);
}

#[test]
fn plan_same_path_returns_as_is() {
    let plan = plan_destination(
        Path::new("C:/lib/Show/a.mkv"),
        Path::new("C:/lib"),
        Path::new("Show/a.mkv"),
        OrganizeMode::Hardlink,
        |_| true,
    )
    .unwrap();
    assert_eq!(plan.destination, PathBuf::from("C:/lib/Show/a.mkv"));
    assert_eq!(plan.mode, OrganizeMode::Hardlink);
}

#[test]
fn plan_collision_suffixes_before_extension() {
    let taken: HashSet<PathBuf> = [
        PathBuf::from("C:/lib/Show/a.mkv"),
        PathBuf::from("C:/lib/Show/a (2).mkv"),
    ]
    .into_iter()
    .collect();
    let plan = plan_destination(
        Path::new("C:/src/a.mkv"),
        Path::new("C:/lib"),
        Path::new("Show/a.mkv"),
        OrganizeMode::Hardlink,
        |p| taken.contains(p),
    )
    .unwrap();
    assert_eq!(plan.destination, PathBuf::from("C:/lib/Show/a (3).mkv"));
}

#[test]
fn separator_values_stay_one_component() {
    let mut v = vars();
    v.series = Some("AC/DC".to_owned());
    let rel = render_relative_path("{series}.{ext}", &v).unwrap();
    assert_eq!(rel.components().count(), 1);
    assert_eq!(rel, PathBuf::from("AC_DC.mkv"));
    v.series = Some("AC\\DC".to_owned());
    let rel = render_relative_path("{series}.{ext}", &v).unwrap();
    assert_eq!(rel, PathBuf::from("AC_DC.mkv"));
    // Literal `/` still separates; literal `\` is rejected.
    let rel = render_relative_path("{series}/x.{ext}", &vars()).unwrap();
    assert_eq!(rel.components().count(), 2);
    assert!(render_relative_path("C:\\srv\\{series}.{ext}", &vars()).is_err());
}

#[test]
fn drive_like_template_stays_safe() {
    // `C:` has no drive meaning once pushed as a component; `:` is sanitized.
    let rel = render_relative_path("C:{series}.{ext}", &vars()).unwrap();
    assert_eq!(rel, PathBuf::from("C_My Show.mkv"));
    assert!(!rel.is_absolute());
}

#[test]
fn long_name_keeps_extension() {
    let mut v = vars();
    v.title = Some("t".repeat(150));
    let rel = render_relative_path("{title}.{ext}", &v).unwrap();
    let name = rel.to_string_lossy().into_owned();
    assert!(name.chars().count() <= 100, "{name}");
    assert!(name.ends_with(".mkv"));
    assert!(!name.ends_with('.') && !name.ends_with(' '));
    assert_eq!(sanitize_component(&("s".repeat(120) + ".mkv")).len(), 100);
}

#[test]
fn reserved_names_extended() {
    assert_eq!(sanitize_component("CON .txt"), "_CON .txt");
    assert_eq!(sanitize_component("nul .mkv"), "_nul .mkv");
    assert_eq!(sanitize_component("COM¹"), "_COM¹");
    assert_eq!(sanitize_component("lpt³.mkv"), "_lpt³.mkv");
    assert_eq!(sanitize_component("CONIN$"), "_CONIN$");
    assert_eq!(sanitize_component("conout$.mkv"), "_conout$.mkv");
}

#[test]
fn unicode_and_blank_values() {
    let mut v = vars();
    v.series = Some("アニメ放送".to_owned());
    let rel = render_relative_path("{series}.{ext}", &v).unwrap();
    assert_eq!(rel, PathBuf::from("アニメ放送.mkv"));
    v.series = Some("   ".to_owned());
    let err = render_relative_path("{series}.{ext}", &v).unwrap_err();
    assert!(matches!(
        err,
        pixeltorrent::library::LibraryError::MissingValue(_)
    ));
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn plan_same_path_ignores_case_and_separator() {
    let plan = plan_destination(
        Path::new("C:/LIB/Show/A.MKV"),
        Path::new("C:/lib"),
        Path::new("Show/a.mkv"),
        OrganizeMode::Move,
        |_| true,
    )
    .unwrap();
    assert_eq!(plan.destination, PathBuf::from("C:/lib/Show/a.mkv"));
}

#[test]
#[cfg(all(unix, not(target_os = "macos")))]
fn plan_same_path_is_case_sensitive_on_unix() {
    let plan = plan_destination(
        Path::new("/lib/Show/A.MKV"),
        Path::new("/lib"),
        Path::new("Show/a.mkv"),
        OrganizeMode::Move,
        |p| p == Path::new("/lib/Show/a.mkv"),
    )
    .unwrap();
    assert_eq!(plan.destination, PathBuf::from("/lib/Show/a (2).mkv"));
}

#[test]
fn plan_collision_cap_errors() {
    let err = plan_destination(
        Path::new("C:/src/a.mkv"),
        Path::new("C:/lib"),
        Path::new("Show/a.mkv"),
        OrganizeMode::Move,
        |_| true,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        pixeltorrent::library::LibraryError::Collision(_)
    ));
}
