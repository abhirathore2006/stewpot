use super::*;

const DUSK: &str = r##"
name = "Dusk"
base = "dark"
[colors]
ground = "#1e1a2b"
surface = "#272238"
hover = "#332c48"
code = "#191524"
text = "#ece7f5"
quiet = "#b9aed0"
accent = "#c9b6ff"
on_accent = "#1e1a2b"
side = "#14101f"
"##;

fn why(text: &str) -> String {
    parse(text).unwrap_err().to_string()
}

fn themes() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir(t.path().join("themes")).unwrap();
    t
}

fn put(t: &tempfile::TempDir, name: &str, text: &str) -> PathBuf {
    let p = t.path().join("themes").join(name);
    std::fs::write(&p, text).unwrap();
    p
}

/// Else a theme that sets one color would be refused for what Stewpot chose itself.
#[test]
fn the_built_in_themes_can_be_read_with_every_setting() {
    for b in BUILT_IN {
        let t = built_in(b.0).unwrap();
        assert_eq!((t.based_on(), t.info.high_contrast), (b.0, b.3));
        for (v, _) in VISIONS {
            assert_eq!(t.problems(v), Vec::<String>::new(), "{} {v:?}", b.0);
        }
        // Every role and everything that is compared is in the style sheet.
        assert_eq!(t.colors().len(), ROLES.len());
        assert!(t.result().page.is_empty() && t.result().page_states.is_empty());
    }
}

/// The example in the documentation works, sets everything, and the table has every color.
#[test]
fn the_documentation_is_right() {
    let doc = include_str!("../../../../docs/themes.md").replace("\r\n", "\n");
    let t = parse(doc.split("```toml\n").nth(1).unwrap().split("```").next().unwrap()).unwrap();
    assert_eq!((t.given.len(), t.info.visions.len()), (ROLES.len(), VISIONS.len()));
    let table = doc.split("| --- | --- | --- |\n").nth(1).unwrap().split("\n\n").next().unwrap();
    for (role, _) in ROLES {
        assert!(table.lines().any(|l| l.split(" | ").next().unwrap().contains(&format!("`{role}`"))), "{role}");
    }
}

#[test]
fn what_is_left_out_comes_from_the_base() {
    let t = parse(DUSK).unwrap();
    let (mine, dark) = (t.colors(), built_in("dark").unwrap().colors());
    assert_eq!((mine["ground"], mine["added"]), (0x1e1a2b, dark["added"]));
    let r = t.result();
    assert_eq!((r.colors["ground"].as_str(), r.page["ground"].as_str()), ("#1e1a2b", "#1e1a2b"));
    assert!(!r.page.contains_key("added") && !r.page_states.contains_key("added"), "what the base has is not said again");
    // What has no role of its own follows one: here the side, which is no longer that of the base.
    assert_ne!(r.page["side-on"], format!("#{:06x}", sheet().of("dark", ThemeVision::Default)["side-on"]));
    assert_eq!(t.terminal()[..2], [dark["warning"], dark["success"]]);
    assert_eq!((t.terminal()[6], t.terminal()[10]), (0x332c48, 0xece7f5));
    // The brand is the main button of the theme, unless that cannot be read as text.
    assert_eq!(t.terminal()[9], 0xc9b6ff);
    let faint = parse(&DUSK.replace("accent = \"#c9b6ff\"\non_accent = \"#1e1a2b\"", "accent = \"#7a68b5\"\non_accent = \"#ffffff\"")).unwrap();
    assert_eq!(faint.terminal()[9], faint.terminal()[0]);
}

#[test]
fn what_is_no_theme_is_refused_and_says_why() {
    let with = |l: &str| format!("{DUSK}{l}\n");
    assert!(why(&with("css = \"body { display: none }\"")).contains("no color named css"));
    assert!(why(&format!("css = \"x\"\n{DUSK}")).contains("line 1: unknown field `css`"));
    assert!(why("name = \"x\"").contains("base"));
    assert!(why("name = \"x\"\nbase = \"blue\"").contains("line 2"));
    assert!(why("name = \"x\"\nbase = \"dark\"\ncontrast = \"low\"").contains("line 3"));
    for bad in ["red", "#fff", "#12345g", "#1234567", "rgb(0,0,0)", "#ffffff;}*{x:y", "var(--text)", "url(https://example.com)", "", "#+12345"] {
        assert!(why(&with(&format!("line = \"{bad}\""))).contains("a color is written as #1d3b4a"), "{bad}");
    }
    let long = why(&with(&format!("line = \"{}\u{202e}\"", "x".repeat(9000))));
    assert!(long.len() < 200, "{long}");
}

#[test]
fn a_name_is_safe_to_show() {
    let named = |n: &str| parse(&DUSK.replace("\"Dusk\"", &toml::Value::String(n.into()).to_string()));
    for good in ["Dusk", "Dämmerung 2", "夕暮れ", "Anna's (warm)", "सांझ"] {
        assert_eq!(named(good).unwrap().info.name, good);
    }
    for bad in ["", " Dusk", "a\nb", "a\u{1b}[31m", "a\u{202e}b", "a\u{200b}b", "a\u{a0}b", "a\u{3164}", "dark", "Light, high contrast", &"x".repeat(41)] {
        assert!(named(bad).unwrap_err().to_string().contains("name"), "{bad:?}");
    }
}

/// The pair and the contrast are said, for text and for signs.
#[test]
fn a_theme_that_cannot_be_read_is_refused() {
    // 2.7 to 1, which looks fine to some.
    let e = why(&DUSK.replace("#ece7f5", "#6b6580"));
    assert!(e.contains("text on ground has a contrast of 3.") || e.contains("text on ground has a contrast of 2."), "{e}");
    assert!(e.contains("and 4.5 is needed"), "{e}");
    // Of two pairs with the same names, the one that is further from what it needs is said.
    let e = why("name = \"x\"\nbase = \"dark\"\n[colors]\nground = \"#777777\"");
    assert!(e.contains("warning on ground has a contrast of 2.00, and 4.5 is needed"), "{e}");
    // The side has three shades, and the one on which its text is least clear is said.
    let t = parse(DUSK).unwrap();
    let on = |s: &str| Theme { given: t.given.clone().into_iter().chain([("on_side".into(), hex(s).unwrap())]).collect(), ..t.clone() };
    let (all, off) = (on("#808080").page(ThemeVision::Default), on("#808080").unreadable(ThemeVision::Default));
    let said = off.iter().find(|p| (p.front, p.back) == ("on_side", "side")).unwrap().has;
    assert!(said == contrast(all["on-rim"], all["side-on"]) && said < contrast(all["on-rim"], all["side-hover"]) && contrast(all["on-rim"], all["side-hover"]) < 4.5, "{said}");
    let e = why(&format!("{DUSK}border = \"#3a3352\"\n"));
    assert!(e.contains("border on ground has a contrast of 1.") && e.contains("and 3 is needed"), "{e}");
    // A button nobody sees, and a side that hides what waits there.
    assert!(why(&DUSK.replace("accent = \"#c9b6ff\"\non_accent = \"#1e1a2b\"", "accent = \"#2a2440\"\non_accent = \"#ffffff\"")).contains("accent on ground"));
    assert!(why(&DUSK.replace("#14101f", "#f0f0f0")).contains("on side"));
    // Many at once are cut.
    let e = why(&DUSK.replace("#1e1a2b", "#999999").replace("#272238", "#999999"));
    assert!(e.contains(" more") && e.len() < 900, "{e}");
}

/// Just below is refused, and is not said to be enough.
#[test]
fn a_contrast_is_never_rounded_up() {
    // 4.48 and 4.54 on white: the pair everybody knows.
    let (no, yes) = (contrast(0x777777, 0xffffff), contrast(0x767676, 0xffffff));
    assert!(no < 4.5 && yes >= 4.5, "{no} {yes}");
    assert_eq!(Pair { front: "a", back: "b", has: 4.4999, least: 4.5 }.say(), "a on b has a contrast of 4.49, and 4.5 is needed");
    let light = |quiet: &str| parse(&format!("name = \"x\"\nbase = \"light\"\n[colors]\nground = \"#ffffff\"\nsurface = \"#ffffff\"\nhover = \"#ffffff\"\ncode = \"#ffffff\"\nadded_line = \"#ffffff\"\nremoved_line = \"#ffffff\"\nquiet = \"{quiet}\""));
    assert!(light("#777777").unwrap_err().to_string().contains("quiet on ground has a contrast of 4.47"));
    assert!(light("#767676").is_ok());
}

/// The background of a terminal is not the theme's, and may be lighter than a black one of the theme.
#[test]
fn colors_have_to_work_in_a_terminal_too() {
    let black = "name = \"x\"\nbase = \"dark\"\n[colors]\nground = \"#000000\"\nsurface = \"#000000\"\nhover = \"#000000\"\ncode = \"#000000\"\nadded_line = \"#000000\"\nremoved_line = \"#000000\"\nadded_word = \"#000000\"\nremoved_word = \"#000000\"\n";
    assert!(parse(black).is_ok());
    let e = why(&format!("{black}success = \"#008a00\"\n"));
    assert!(e.starts_with("success on the background of a terminal") && !e.contains(';'), "{e}");
}

#[test]
fn a_high_contrast_theme_is_held_to_more() {
    let high = "name = \"x\"\nbase = \"light\"\ncontrast = \"high\"\n[colors]\nquiet = ";
    assert!(parse(&format!("{high}\"#333333\"")).unwrap().info.high_contrast);
    assert!(why(&format!("{high}\"#666666\"")).contains("and 7 is needed"));
    assert!(why(&format!("{high}\"#333333\"\nline = \"#cccccc\"")).contains("line on ground"));
}

#[test]
fn light_and_dark_are_what_they_say() {
    for (id, said, wrong) in [("light", "dark", "its text is darker"), ("dark", "light", "its text is lighter")] {
        let all: String = built_in(id).unwrap().colors().iter().map(|(r, c)| format!("{r} = \"#{c:06x}\"\n")).collect();
        assert!(parse(&format!("name = \"x\"\nbase = \"{id}\"\n[colors]\n{all}")).is_ok());
        assert!(why(&format!("name = \"x\"\nbase = \"{said}\"\n[colors]\n{all}")).contains(wrong));
    }
}

/// The setting for color vision decides about states, changes and code, and a theme on which those cannot be read is not
/// used with it.
#[test]
fn color_vision_stays_above_a_theme() {
    let t = parse(&format!("{DUSK}added = \"#ffffff\"\ncomment = \"#ffffff\"\nattention = \"#ffffff\"\n")).unwrap();
    assert_eq!(t.info.visions, VISIONS.map(|v| v.0));
    let r = t.result();
    for state in ["added", "t-comment", "ember"] {
        assert!(r.page_states.contains_key(state) && !r.page.contains_key(state), "{state}");
        for (v, _) in &VISIONS[1..] {
            assert_eq!(t.page(*v)[state], sheet().of("dark", *v)[state], "{state} {v:?}");
        }
    }
    assert_eq!(t.page(ThemeVision::RedGreen)["ground"], 0x1e1a2b);
    // A ground as light as this one works with its own colors, and not with the magenta made for the built-in one.
    let grey = "name = \"x\"\nbase = \"dark\"\n[colors]\nground = \"#464646\"\nsurface = \"#464646\"\nhover = \"#464646\"\ncode = \"#464646\"\nadded_line = \"#464646\"\nremoved_line = \"#464646\"\nadded_word = \"#464646\"\nremoved_word = \"#464646\"\nquiet = \"#ffffff\"\nborder = \"#ffffff\"\nwarning = \"#ffffff\"\nkeyword = \"#ffffff\"\nstring = \"#ffffff\"\nnumber = \"#ffffff\"\ntype = \"#ffffff\"\nfunction = \"#ffffff\"\ncomment = \"#ffffff\"\nsuccess = \"#ffffff\"\nadded = \"#ffffff\"\n";
    let t = parse(grey).unwrap();
    assert!(t.info.visions.contains(&ThemeVision::Default) && !t.info.visions.contains(&ThemeVision::BlueYellow), "{:?}", t.info.visions);
    assert!(!t.problems(ThemeVision::BlueYellow).is_empty());
}

/// The setting decides about states only: the buttons of a theme stay as they are.
#[test]
fn buttons_of_a_theme_stay_with_every_setting() {
    let t = parse(DUSK).unwrap();
    for (v, _) in VISIONS {
        assert_eq!((t.page(v)["strong"], t.page(v)["side-button"]), (0xc9b6ff, t.colors()["on_side"]), "{v:?}");
    }
}

/// The colors for who sees fewer of them are made for the dark side of the built-in themes.
#[test]
fn a_light_side_works_with_every_setting() {
    let light = |hot: &str| parse(&format!("name = \"x\"\nbase = \"light\"\n[colors]\nside = \"#ece0ca\"\non_side = \"#2b2118\"\nside_quiet = \"#594a3a\"\n{hot}"));
    let t = light("side_attention = \"#8c3200\"").unwrap();
    assert_eq!(t.info.visions, VISIONS.map(|v| v.0));
    assert_eq!((t.page(ThemeVision::Default)["side-hot"], t.page(ThemeVision::RedGreen)["side-hot"]), (0x8c3200, 0x2b2118));
    let r = t.result();
    assert_eq!((r.page["side-hot"].as_str(), r.page_states["side-hot"].as_str()), ("#2b2118", "#8c3200"));
    // Without a color of its own it would be the pale one of the base.
    assert!(light("").unwrap_err().to_string().contains("side_attention on side"));
}

#[test]
fn the_folder_is_read_with_limits() {
    let t = themes();
    let dir = t.path().join("themes");
    assert_eq!(own(&t.path().join("none")).themes.len(), 4);
    assert!(own(&t.path().join("none")).refused.is_empty());
    put(&t, "dusk.toml", DUSK);
    put(&t, "notes.txt", "not looked at");
    put(&t, "dark.toml", DUSK);
    put(&t, "import.toml", DUSK);
    put(&t, "My Theme.toml", DUSK);
    put(&t, "huge.toml", &format!("{DUSK}#{}", "x".repeat(MAX_BYTES as usize)));
    let l = own(&dir);
    assert_eq!(l.themes.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["light", "dark", "light-high-contrast", "dark-high-contrast", "dusk"]);
    let why = |f: &str| l.refused.iter().find(|r| r.file == f).unwrap().why.clone();
    assert_eq!(l.refused.len(), 4);
    assert!(why("dark.toml").contains("taken") && why("import.toml").contains("taken") && why("My Theme.toml").contains("small letters") && why("huge.toml").contains("larger than 16 KB"));
    assert_eq!((l.themes[4].from, l.themes[0].from), (ThemeFrom::User, ThemeFrom::BuiltIn));
    assert_eq!(get_own(&dir, "dusk").unwrap().info.name, "Dusk");
    assert_eq!(get(t.path(), &crate::admin::Place::for_tests(&t.path().join("none"), t.path()), "dark").unwrap().info.from, ThemeFrom::BuiltIn, "a file does not take the place of a built-in one");
    // Gone and broken are two things.
    assert!(get_own(&dir, "dawn").unwrap_err().gone() && !get_own(&dir, "huge").unwrap_err().gone());
    std::fs::write(t.path().join("outside.toml"), DUSK).unwrap();
    for path in ["../outside", "/etc/passwd", "a/b", "", "..", "Dusk"] {
        assert!(get_own(&dir, path).unwrap_err().gone(), "{path}");
    }
    for i in 0..MAX_FILES {
        put(&t, &format!("t{i}.toml"), DUSK);
    }
    let l = own(&dir);
    assert_eq!((l.themes.len(), l.refused.len()), (4, 1));
    assert!(l.refused[0].why.contains("more than 100") && get_own(&dir, "dusk").unwrap_err().to_string().contains("more than 100"));
}

#[cfg(unix)]
#[test]
fn a_link_leads_out_of_no_folder() {
    let t = themes();
    let (dir, out) = (t.path().join("themes"), t.path().join("secret.toml"));
    std::fs::write(&out, "key = \"sk-plum\"").unwrap();
    put(&t, "dusk.toml", DUSK);
    std::os::unix::fs::symlink(&out, dir.join("out.toml")).unwrap();
    std::os::unix::fs::symlink("dusk.toml", dir.join("same.toml")).unwrap();
    let e = get_own(&dir, "out").unwrap_err().to_string();
    assert!(e.contains("link out of its folder") && !e.contains("plum"), "{e}");
    assert_eq!(get_own(&dir, "same").unwrap().info.id, "same");
    // A pipe would hold whoever reads it.
    assert!(std::process::Command::new("mkfifo").arg(dir.join("pipe.toml")).status().unwrap().success());
    assert!(get_own(&dir, "pipe").unwrap_err().to_string().contains("not a file"));
    // The folder of a plugin is the limit for it.
    let of = |root: &Path| Origin::Plugin { plugin: "acme".into(), name: "dusk".into(), root: root.into() };
    let theme = load(&dir.join("dusk.toml"), &of(&dir)).unwrap();
    assert_eq!((theme.info.id.as_str(), theme.info.from, theme.info.plugin.as_deref()), ("acme.dusk", ThemeFrom::Plugin, Some("acme")));
    std::fs::create_dir(t.path().join("plugin")).unwrap();
    assert!(load(&dir.join("dusk.toml"), &of(&t.path().join("plugin"))).unwrap_err().to_string().contains("out of its folder"));
}

// Colors made up for this test.
const OLD: &str = "scheme: \"Plum Orchard\"\nauthor: \"Anna (https://example.com)\"\nbase00: \"241f31\"\nbase01: \"2f2940\"\nbase02: \"443c5a\"\nbase03: \"5e5478\"\nbase04: \"a79cbf\"\nbase05: \"ded8ea\"\nbase06: \"ebe6f4\"\nbase07: \"f7f4fb\"\nbase08: \"e0637c\"\nbase09: \"e59a5c\"\nbase0A: \"e3c56b\"\nbase0B: \"86c07a\"\nbase0C: \"6fc3c0\"\nbase0D: \"6f9be0\"\nbase0E: \"b68ae0\"\nbase0F: \"b0765a\"\n";

fn new_format(more: &str) -> String {
    let colors: String = OLD.lines().filter(|l| l.starts_with("base")).map(|l| format!("  {}\n", l.replace(": \"", ": \"#"))).collect();
    format!("---\nsystem: 'base16' # a comment\nname: Plum Orchard\nauthor: \"Anna\"\nvariant: \"dark\"\npalette:\n{colors}{more}")
}

#[test]
fn base16_and_base24_are_imported_and_made_readable() {
    let i = import(OLD).unwrap();
    assert_eq!(i.id, "plum-orchard");
    let t = parse(&i.toml).unwrap();
    assert_eq!((t.info.name.as_str(), t.info.base, t.colors()["ground"], t.colors()["text"]), ("Plum Orchard", ThemeBase::Dark, 0x241f31, 0xded8ea));
    // Comments in such themes are too faint nearly always.
    assert!(i.changed.iter().any(|c| c.starts_with("comment: #5e5478 is now #")), "{:?}", i.changed);
    assert!(!i.changed.iter().any(|c| c.starts_with("text:") || c.starts_with("ground:")), "{:?}", i.changed);
    assert_eq!(parse(&import(&new_format("")).unwrap().toml).unwrap().colors(), t.colors(), "both formats say the same");
    let bright = import(&new_format("  base10: \"#1c1826\"\n  base11: \"#15121d\"\n  base12: \"#ff9db0\"\n  base13: \"#ffe08a\"\n  base14: \"#a5e098\"\n  base15: \"#8fe0dd\"\n  base16: \"#9bbcf5\"\n  base17: \"#d0aff2\"\n")).unwrap();
    assert!(bright.toml.contains("danger = \"#ff9db0\"") && bright.toml.starts_with("# From the base24"), "{}", bright.toml);
    // A light one, turned around.
    let light = OLD.replace("241f31", "faf7ff").replace("2f2940", "efeaf7").replace("443c5a", "ddd5ea").replace("ded8ea", "3a3347").replace("a79cbf", "6a607d");
    assert_eq!(parse(&import(&light).unwrap().toml).unwrap().info.base, ThemeBase::Light);
}

#[test]
fn an_import_is_strict() {
    let why = |s: &str| import(s).unwrap_err().to_string();
    assert!(why(&OLD.replace("base0F: \"b0765a\"\n", "")).contains("base0F is missing"));
    assert!(why("name: x").contains("not a base16"));
    assert!(why(&OLD.replace("\"b0765a\"", "\"b0765\"")).contains("base0F is b0765, which is no color"));
    assert!(why(&format!("{OLD}css: \"x\"")).contains("line 19: css does not belong"));
    assert!(why(&format!("{OLD}base0F: \"b0765a\"")).contains("twice"));
    assert!(why(&format!("{OLD}base18: \"b0765a\"")).contains("does not belong"));
    assert!(why(&OLD.replace("\"Plum Orchard\"", "&a [x]")).contains("line 1"));
    assert!(why(&OLD.replace("\"Plum Orchard\"", "\"Plum\\u202e\"")).contains("line 1"));
    assert!(why(&OLD.replace("Plum Orchard", "Plum\u{202e}")).contains("name"));
    assert!(why(&new_format("description:\n  nested: \"x\"\n")).contains("nested does not belong"));
    assert!(why(&new_format("").replace("\"dark\"", "\"dim\"")).contains("variant is dim"));
    assert!(why(&format!("{OLD}#{}", "x".repeat(MAX_BYTES as usize))).contains("larger"));
    // What a stranger wrote cannot end the comment or the text it is put in.
    let i = import(&OLD.replace("Anna", &format!("Anna\u{85}evil\u{202e}{}", "x".repeat(200))).replace("Plum Orchard", "It's 'plum'")).unwrap();
    assert_eq!(parse(&i.toml).unwrap().info.name, "It's 'plum'");
    let first = i.toml.lines().next().unwrap();
    assert!(first.contains("by Anna evil x") && !first.chars().any(hidden) && first.len() < 180, "{first}");
}
