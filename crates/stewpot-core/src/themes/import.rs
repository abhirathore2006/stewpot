//! Themes in the base16 and base24 formats: YAML with 16 or 24 colours. Only the few lines that such a file has are
//! understood, and anything else is refused, so no library for YAML is needed.

use std::collections::BTreeMap;

use super::*;

/// A theme that was read from another format.
#[derive(Clone, Debug, PartialEq)]
pub struct Imported {
    /// An ID made of its name. Empty when that has no letters that an ID can have.
    pub id: String,
    /// The file to write.
    pub toml: String,
    /// Colors that could not be read as they were, and what became of them.
    pub changed: Vec<String>,
}

/// Which of the 16 colors a role has. The rest are mixed below.
const FROM: [(&str, &str); 24] = [
    ("text", "base05"),
    ("quiet", "base04"),
    ("ground", "base00"),
    ("surface", "base01"),
    ("code", "base00"),
    ("line", "base02"),
    ("border", "base03"),
    ("accent", "base0D"),
    ("on_accent", "base00"),
    ("focus", "base0D"),
    ("side", "base01"),
    ("on_side", "base05"),
    ("side_quiet", "base04"),
    ("side_attention", "base09"),
    ("attention", "base09"),
    ("on_attention", "base00"),
    ("warning", "base09"),
    ("running", "base0A"),
    ("success", "base0B"),
    ("danger", "base08"),
    ("comment", "base03"),
    ("keyword", "base0E"),
    ("number", "base09"),
    ("type", "base0A"),
];
/// The brighter ones that base24 has besides, for a color that is too faint.
const BRIGHT: [(&str, &str); 6] = [("danger", "base12"), ("running", "base13"), ("type", "base13"), ("success", "base14"), ("focus", "base16"), ("keyword", "base17")];

/// Turn a base16 or base24 file into a theme. Such themes are often too faint in places: colors that cannot be read are
/// made lighter or darker, as little as it takes.
pub fn import(text: &str) -> Result<Imported, Refused> {
    if text.len() as u64 > MAX_BYTES {
        return bad(format!("it is larger than {} KB", MAX_BYTES >> 10));
    }
    let all = lines(text)?;
    let of = |k: &str| all.get(k).map(String::as_str);
    let name = of("name").or(of("scheme")).unwrap_or_default().trim();
    let mut base: BTreeMap<String, u32> = BTreeMap::new();
    for (k, v) in all.iter().filter(|(k, _)| k.starts_with("base")) {
        let Some(c) = hex(&format!("#{}", v.trim_start_matches('#'))) else { return bad(format!("{k} is {}, which is no color", shown(v, 40))) };
        base.insert(k.clone(), c);
    }
    let missing: Vec<String> = (0..16).map(|i| format!("base{i:02X}")).filter(|k| !base.contains_key(k)).collect();
    if !missing.is_empty() {
        return bad(format!("it is not a base16 or base24 theme: {} missing", if missing.len() > 3 { "colors are".into() } else { missing.join(", ") + " is" }));
    }
    let dark = match of("variant") {
        Some("dark") => true,
        Some("light") => false,
        Some(v) => return bad(format!("its variant is {}, and only dark and light are known", shown(v, 20))),
        None => light(base["base05"]) > light(base["base00"]),
    };
    let mut given: Colors = FROM.iter().map(|(r, b)| (r.to_string(), base[*b])).collect();
    let (ground, red, green) = (base["base00"], base["base08"], base["base0B"]);
    for (role, c) in [
        // As the second background is often that of a selected line, what is pointed at lies between.
        ("hover", mix(base["base01"], base["base02"], 0.4)),
        ("string", green),
        ("function", base["base0D"]),
        ("added", green),
        ("removed", red),
        ("added_line", mix(ground, green, 0.12)),
        ("removed_line", mix(ground, red, 0.12)),
        ("added_word", mix(ground, green, 0.2)),
        ("removed_word", mix(ground, red, 0.2)),
    ] {
        given.insert(role.into(), c);
    }
    let mut theme = Theme { info: ThemeInfo { name: name.into(), base: if dark { ThemeBase::Dark } else { ThemeBase::Light }, ..Default::default() }, given };
    let before = theme.given.clone();
    for (role, bright) in BRIGHT {
        if let Some(c) = base.get(bright).filter(|_| theme.unreadable(ThemeVision::Default).iter().any(|p| p.front == role)) {
            theme.given.insert(role.into(), *c);
        }
    }
    // Each round moves what is too close by a little. White or black is reached before the rounds are over.
    for _ in 0..80 {
        let (off, now) = (theme.unreadable(ThemeVision::Default), theme.colors());
        for p in &off {
            let (Some(front), Some(c)) = (now.get(p.front), theme.given.get_mut(p.front)) else { continue };
            let back = now.get(p.back).copied().unwrap_or(ground);
            let pole = if contrast(0xFFFFFF, back) > contrast(0x000000, back) { 0xFFFFFF } else { 0x000000 };
            // At least one step, or a dark color would stay where it is.
            let next = mix(*front, pole, 0.05);
            *c = if next == *front { pole } else { next };
        }
        if off.is_empty() {
            break;
        }
    }
    let changed = before.iter().filter(|(r, c)| theme.given[*r] != **c).map(|(r, c)| format!("{r}: #{c:06x} is now #{:06x}", theme.given[r])).collect();
    let mut out = format!("# From the {} theme of this name{}.\n", if base.len() > 16 { "base24" } else { "base16" }, of("author").map(|a| format!(", by {}", shown(a, 100))).unwrap_or_default());
    out += &format!("name = {}\nbase = \"{}\"\n\n[colors]\n", toml::Value::String(name.into()), if dark { "dark" } else { "light" });
    for (role, _) in ROLES {
        if let Some(c) = theme.given.get(role) {
            out += &format!("{role} = \"#{c:06x}\"\n");
        }
    }
    // What is written has to be a theme, with a name that is safe to show. This also says what is wrong when it could not be put right.
    parse(&out)?;
    Ok(Imported { id: id_of(name), toml: out, changed })
}

fn id_of(name: &str) -> String {
    let dashed: String = name.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    dashed.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
}

/// `key: value` in each line, and the colors also below `palette:`.
fn lines(text: &str) -> Result<BTreeMap<String, String>, Refused> {
    const KEYS: [&str; 8] = ["system", "name", "scheme", "slug", "author", "variant", "description", "palette"];
    let (mut out, mut inside) = (BTreeMap::new(), false);
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let (at, trimmed) = (i + 1, line.trim());
        if trimmed.is_empty() || trimmed.starts_with('#') || (trimmed == "---" && out.is_empty()) {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else { return bad(format!("line {at} is not \"name: value\"")) };
        // A color is a key of the file itself in the older format, and has capitals or not.
        let key = key.trim().trim_matches(['"', '\'']);
        let color = key.strip_prefix("base").filter(|d| d.len() == 2 && u8::from_str_radix(d, 16).is_ok_and(|n| n < 24 && !d.starts_with('+')));
        let key = color.map_or(key.to_string(), |d| format!("base{}", d.to_ascii_uppercase()));
        let deeper = line.starts_with([' ', '\t']);
        if deeper != (inside && color.is_some()) || (color.is_none() && !KEYS.contains(&key.as_str())) {
            return bad(format!("line {at}: {} does not belong in a base16 or base24 theme", shown(&key, 40)));
        }
        let value = plain(value.trim()).ok_or_else(|| Refused::Bad(format!("line {at}: the value is not a simple text")))?;
        if key == "palette" {
            if !value.is_empty() {
                return bad(format!("line {at}: the colors belong below palette, one in a line"));
            }
            inside = true;
            continue;
        }
        inside &= color.is_some();
        if out.insert(key.clone(), value).is_some() {
            return bad(format!("line {at}: {key} is there twice"));
        }
    }
    Ok(out)
}

/// A value of one line, without its quotes and the comment behind it.
fn plain(v: &str) -> Option<String> {
    match v.chars().next() {
        Some(q @ ('"' | '\'')) => {
            let (inner, rest) = v[1..].split_once(q)?;
            let rest = rest.trim();
            (!inner.contains('\\') && (rest.is_empty() || rest.starts_with('#'))).then(|| inner.to_string())
        }
        // In YAML these begin something else than a text.
        Some('[' | '{' | '&' | '*' | '!' | '|' | '>' | '%' | '@' | '`') => None,
        // A bare #aabbcc is a comment in YAML, and what people mean is clear.
        Some('#') => Some(v.split_whitespace().next().unwrap_or_default().to_string()),
        _ => Some(v.split(" #").next().unwrap_or_default().trim().to_string()),
    }
}
