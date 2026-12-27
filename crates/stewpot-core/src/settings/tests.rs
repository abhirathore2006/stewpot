//! The rest is in `stewpot-server/tests/settings.rs`: what may be reached holds for a whole program, so
//! tests that change it are in one of their own.

use super::*;

#[test]
fn an_editor_that_saves_while_a_change_is_made_wins() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    std::fs::write(&file, "mode = \"plan\"\n").unwrap();
    let change = |save: bool| -> Result<(), Refused> {
        let edit = |d: &mut DocumentMut| {
            put(d.as_table_mut(), "mode", Some(value("manual")));
            Ok(())
        };
        let good = |_: &str, _: &str| {
            if save {
                std::fs::write(&file, "mode = \"auto\"\n")?;
            }
            Ok(())
        };
        edit_plain(dir.path(), |_| Ok(()), edit, good)
    };
    assert!(change(true).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mode = \"auto\"\n");
    change(false).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mode = \"manual\"\n");
}

#[test]
fn nothing_is_put_where_the_file_has_something_else() {
    for text in ["masking = 1\n", "[masking]\nkinds = 1\n"] {
        let mut d: DocumentMut = text.parse().unwrap();
        assert!(Setting::parse("masking.kinds.email", &json!("hide")).unwrap().write(&mut d).is_err());
    }
    // A table in one line stays one.
    let mut d: DocumentMut = "masking = { kinds = { email = \"hide\" } }\n".parse().unwrap();
    Setting::parse("masking.kinds.phone", &json!("refuse")).unwrap().write(&mut d).unwrap();
    assert_eq!(d.to_string(), "masking = { kinds = { email = \"hide\" , phone = \"refuse\" } }\n");
}
