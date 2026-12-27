//! What a remote agent says about itself: its A2A agent card, and the signatures on it.
//!
//! A card is the word of a stranger. It decides nothing here except which address of the same server is
//! spoken to, and whether it can stream. A signature proves something only with a key that the user got
//! from the maker, so a key that the card itself points to (`jku`) is never fetched.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use reqwest::Url;
use ring::signature::{self, RsaPublicKeyComponents, UnparsedPublicKey};
use serde_json::{Map, Value};
use stewpot_core::questions::tidy;

/// The version of A2A that is spoken with other agents (ADP-10).
pub(crate) const VERSION: &str = "1.0";

/// What is used of a card.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Card {
    /// Where to send messages.
    pub(crate) url: Url,
    pub(crate) tenant: Option<String>,
    pub(crate) streaming: bool,
    /// What it claims to be, in one line for people.
    pub(crate) about: String,
}

/// Read a card that was found at `from`. `endpoint`: the user named the address to send to.
pub(crate) fn read(card: &Value, from: &Url, endpoint: Option<&str>, keys: Option<&str>) -> Result<Card, String> {
    let name = card["name"].as_str().filter(|n| !n.trim().is_empty()).ok_or("its card has no name")?;
    let signed = match (keys, card["signatures"].as_array().is_some_and(|s| !s.is_empty())) {
        (Some(keys), _) => {
            verify(card, keys)?;
            "its card is signed with a key you gave"
        }
        (None, true) => "its card is signed, but there is no key of yours to check that with (card_keys)",
        (None, false) => "its card is not signed",
    };
    let required = card["capabilities"]["extensions"].as_array().into_iter().flatten().find(|e| e["required"] == true);
    if let Some(e) = required {
        return Err(format!("it only works with an extension that Stewpot does not have: {}", tidy(e["uri"].as_str().unwrap_or("(no name)"), 200)));
    }
    let endpoint = endpoint.map(Url::parse).transpose().map_err(|_| "endpoint is not a web address")?;
    let mut elsewhere = None;
    for i in card["supportedInterfaces"].as_array().into_iter().flatten() {
        let version = i["protocolVersion"].as_str().unwrap_or_default();
        if i["protocolBinding"] != "JSONRPC" || version != VERSION && !version.starts_with("1.0.") {
            continue;
        }
        let Ok(url) = Url::parse(i["url"].as_str().unwrap_or_default()) else { continue };
        // The card must not choose who gets the key and the task.
        let ours = match &endpoint {
            Some(e) => *e == url,
            None => url.origin() == from.origin(),
        };
        if !ours || !url.username().is_empty() || url.password().is_some() {
            elsewhere.get_or_insert(url);
            continue;
        }
        let by = card["provider"]["organization"].as_str().filter(|o| !o.trim().is_empty()).map(|o| format!(" by \"{}\"", tidy(o, 100))).unwrap_or_default();
        return Ok(Card {
            url,
            tenant: i["tenant"].as_str().filter(|t| !t.is_empty()).map(String::from),
            streaming: card["capabilities"]["streaming"] == true,
            about: format!("it calls itself \"{}\"{by}; {signed}", tidy(name, 100)),
        });
    }
    Err(match elsewhere {
        Some(u) => format!("its card says to send messages to {}. If that is right, set endpoint to that address", tidy(u.as_str(), 500)),
        None => format!("its card offers no JSON-RPC interface of A2A {VERSION}, which is the only one Stewpot speaks"),
    })
}

/// Check that one of `keys`, a JSON Web Key or a set of them, signed the card.
pub(crate) fn verify(card: &Value, keys: &str) -> Result<(), String> {
    let set: Value = serde_json::from_str(keys).map_err(|_| "card_keys does not hold a JSON Web Key or a set of them")?;
    let keys: Vec<&Value> = match set["keys"].as_array() {
        Some(k) => k.iter().collect(),
        None => vec![&set],
    };
    let mut bare = card.clone();
    bare.as_object_mut().ok_or("its card is not an object")?.remove("signatures");
    // As the specification wants it: without values that say nothing. And as it came, for signers that
    // left them in: that is what they signed.
    let mut short = bare.clone();
    without_defaults(&mut short, "AgentCard");
    let payloads: Vec<String> = [&short, &bare].into_iter().map(canonical).collect::<Result<_, _>>()?;
    let ok = card["signatures"].as_array().into_iter().flatten().take(10).any(|s| {
        let (Some(protected), Some(sig)) = (s["protected"].as_str(), s["signature"].as_str().and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())) else { return false };
        let Some(head) = URL_SAFE_NO_PAD.decode(protected).ok().and_then(|h| serde_json::from_slice::<Value>(&h).ok()) else { return false };
        // Something that must be understood, and is not.
        if head.get("crit").is_some() {
            return false;
        }
        let alg = head["alg"].as_str().unwrap_or_default();
        let ours = keys.iter().filter(|k| k["kid"] == head["kid"] || k.get("kid").is_none() && keys.len() == 1);
        ours.into_iter().any(|k| {
            payloads.iter().any(|p| signed_by(k, alg, format!("{protected}.{}", URL_SAFE_NO_PAD.encode(p)).as_bytes(), &sig))
        })
    });
    if ok { Ok(()) } else { Err("no signature on its card was made with a key in card_keys, so nothing was sent to it".into()) }
}

/// Whether the key fits the algorithm and made the signature.
fn signed_by(key: &Value, alg: &str, what: &[u8], sig: &[u8]) -> bool {
    let part = |n: &str| key[n].as_str().and_then(|v| URL_SAFE_NO_PAD.decode(v).ok());
    let kind = (key["kty"].as_str().unwrap_or_default(), key["crv"].as_str().unwrap_or_default());
    if key.get("alg").is_some_and(|a| a != alg) || key.get("use").is_some_and(|u| u != "sig") {
        return false;
    }
    let point = || Some([vec![4], part("x")?, part("y")?].concat());
    let check = |how: &'static dyn signature::VerificationAlgorithm, k: Option<Vec<u8>>| k.is_some_and(|k| UnparsedPublicKey::new(how, k).verify(what, sig).is_ok());
    match (alg, kind) {
        ("ES256", ("EC", "P-256")) => check(&signature::ECDSA_P256_SHA256_FIXED, point()),
        ("ES384", ("EC", "P-384")) => check(&signature::ECDSA_P384_SHA384_FIXED, point()),
        ("EdDSA" | "Ed25519", ("OKP", "Ed25519")) => check(&signature::ED25519, part("x")),
        ("RS256", ("RSA", _)) => match (part("n"), part("e")) {
            (Some(n), Some(e)) => RsaPublicKeyComponents { n, e }.verify(&signature::RSA_PKCS1_2048_8192_SHA256, what, sig).is_ok(),
            _ => false,
        },
        _ => false,
    }
}

/// Fields of a message that stay when they are empty: required ones, and those marked `optional`.
/// Then those that hold messages, by the type of these. From `a2a.proto` 1.0.
fn fields(of: &str) -> (&'static [&'static str], &'static [(&'static str, &'static str)]) {
    match of {
        "AgentCard" => (
            &["name", "description", "supportedInterfaces", "version", "documentationUrl", "capabilities", "defaultInputModes", "defaultOutputModes", "skills", "iconUrl"],
            &[
                ("supportedInterfaces", "AgentInterface"),
                ("provider", "AgentProvider"),
                ("capabilities", "AgentCapabilities"),
                ("securitySchemes", "map SecurityScheme"),
                ("securityRequirements", "SecurityRequirement"),
                ("skills", "AgentSkill"),
            ],
        ),
        "AgentInterface" => (&["url", "protocolBinding", "protocolVersion"], &[]),
        "AgentProvider" => (&["url", "organization"], &[]),
        "AgentCapabilities" => (&["streaming", "pushNotifications", "extendedAgentCard"], &[("extensions", "AgentExtension")]),
        // `params` is free JSON, in which nothing is a default.
        "AgentExtension" => (&["params"], &[("params", "free")]),
        "AgentSkill" => (&["id", "name", "description", "tags"], &[("securityRequirements", "SecurityRequirement")]),
        "SecurityRequirement" => (&[], &[("schemes", "map StringList")]),
        "SecurityScheme" => (
            &["apiKeySecurityScheme", "httpAuthSecurityScheme", "oauth2SecurityScheme", "openIdConnectSecurityScheme", "mtlsSecurityScheme"],
            &[
                ("apiKeySecurityScheme", "APIKey"),
                ("httpAuthSecurityScheme", "HTTPAuth"),
                ("oauth2SecurityScheme", "OAuth2"),
                ("openIdConnectSecurityScheme", "OpenIdConnect"),
                ("mtlsSecurityScheme", "Mtls"),
            ],
        ),
        "APIKey" => (&["location", "name"], &[]),
        "HTTPAuth" => (&["scheme"], &[]),
        "OAuth2" => (&["flows"], &[("flows", "OAuthFlows")]),
        "OpenIdConnect" => (&["openIdConnectUrl"], &[]),
        "OAuthFlows" => (
            &["authorizationCode", "clientCredentials", "implicit", "password", "deviceCode"],
            &[("authorizationCode", "OAuthFlow"), ("clientCredentials", "OAuthFlow"), ("deviceCode", "OAuthFlow"), ("implicit", "Mtls"), ("password", "Mtls")],
        ),
        "OAuthFlow" => (&["authorizationUrl", "tokenUrl", "deviceAuthorizationUrl", "scopes"], &[("scopes", "free")]),
        _ => (&[], &[]),
    }
}

fn without_defaults(v: &mut Value, of: &str) {
    match v {
        _ if of == "free" => {}
        Value::Array(a) => a.iter_mut().for_each(|x| without_defaults(x, of)),
        Value::Object(o) => {
            if let Some(of) = of.strip_prefix("map ") {
                return o.values_mut().for_each(|x| without_defaults(x, of));
            }
            let (keep, inner) = fields(of);
            for (name, of) in inner {
                if let Some(x) = o.get_mut(*name) {
                    without_defaults(x, of);
                }
            }
            // A message that is there but empty is not a default, unlike an empty map or list.
            let message = |k: &str| inner.iter().any(|(n, of)| *n == k && !of.starts_with("map "));
            o.retain(|k, x| {
                !x.is_null() && (keep.contains(&k.as_str()) || !(*x == "" || *x == false || *x == 0 || x.as_array().is_some_and(Vec::is_empty) || x.as_object().is_some_and(Map::is_empty) && !message(k)))
            });
        }
        _ => {}
    }
}

/// JSON in the one form of RFC 8785.
fn canonical(v: &Value) -> Result<String, String> {
    fn put(v: &Value, out: &mut String) -> Result<(), String> {
        match v {
            Value::Object(o) => {
                let mut keys: Vec<&String> = o.keys().collect();
                keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
                out.push('{');
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    put(&Value::String(k.clone()), out)?;
                    out.push(':');
                    put(&o[k], out)?;
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    put(x, out)?;
                }
                out.push(']');
            }
            Value::Number(n) => match (n.as_i64(), n.as_f64()) {
                (Some(i), _) if i.unsigned_abs() <= 1 << 53 => out.push_str(&i.to_string()),
                (None, Some(f)) if f.fract() == 0.0 && f.abs() <= (1u64 << 53) as f64 => out.push_str(&(f as i64).to_string()),
                // The rest of what JavaScript does with numbers is not worth having here.
                _ => return Err("its card holds a number that Stewpot cannot check a signature over".into()),
            },
            // The escapes of serde_json are those of the RFC.
            other => out.push_str(&other.to_string()),
        }
        Ok(())
    }
    let mut out = String::new();
    put(v, &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, Ed25519KeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
    use serde_json::json;

    fn card() -> Value {
        json!({
            "name": "Remote", "description": "", "version": "1", "provider": {"organization": "Example", "url": "https://example.com"},
            "supportedInterfaces": [
                {"url": "https://grpc.example.com/", "protocolBinding": "GRPC", "protocolVersion": "1.0"},
                {"url": "https://agent.example.com/a2a", "protocolBinding": "JSONRPC", "protocolVersion": "1.0", "tenant": "t1"},
            ],
            "capabilities": {"streaming": true, "pushNotifications": false, "extensions": []},
            "defaultInputModes": ["text/plain"], "defaultOutputModes": ["text/plain"], "skills": [],
        })
    }

    fn from() -> Url {
        Url::parse("https://agent.example.com/.well-known/agent-card.json").unwrap()
    }

    #[test]
    fn the_canonical_form_is_that_of_the_specification() {
        // The example of section 8.4.1.
        let mut v = json!({"name": "Example Agent", "description": "", "capabilities": {"streaming": false, "pushNotifications": false, "extensions": []}, "skills": []});
        without_defaults(&mut v, "AgentCard");
        assert_eq!(canonical(&v).unwrap(), r#"{"capabilities":{"pushNotifications":false,"streaming":false},"description":"","name":"Example Agent","skills":[]}"#);
        // The order and escapes of RFC 8785, section 3.2.3.
        let v = json!({"\u{20ac}": "Euro", "\r": "CR", "\u{fb33}": "Dalet", "1": "One", "\u{1f600}": "Smile", "\u{80}": "Control", "\u{f6}": "o"});
        let order: Vec<String> = ["CR", "One", "Control", "o", "Euro", "Smile", "Dalet"].map(String::from).into();
        let text = canonical(&v).unwrap();
        let at: Vec<usize> = order.iter().map(|w| text.find(&format!("\"{w}\"")).unwrap()).collect();
        assert!(at.is_sorted(), "{text}");
        assert_eq!(canonical(&json!([1.0, -3, "a\n\u{1f}\"/"])).unwrap(), "[1,-3,\"a\\n\\u001f\\\"/\"]");
        assert!(canonical(&json!(0.1)).is_err());
        // What an extension or a map holds stays as it is, and an empty message is still there.
        let mut v = json!({"capabilities": {"extensions": [{"uri": "u", "required": false, "params": {"a": "", "b": false}}]}, "securitySchemes": {"m": {"mtlsSecurityScheme": {}}}, "securityRequirements": [{"schemes": {"m": {"list": []}}}]});
        without_defaults(&mut v, "AgentCard");
        assert_eq!(v, json!({"capabilities": {"extensions": [{"uri": "u", "params": {"a": "", "b": false}}]}, "securitySchemes": {"m": {"mtlsSecurityScheme": {}}}, "securityRequirements": [{"schemes": {"m": {}}}]}));
    }

    /// The card with a signature, and the key to check it with.
    fn signed(mut c: Value, head: Value, with: impl Fn(&[u8]) -> Vec<u8>) -> Value {
        let mut short = c.clone();
        without_defaults(&mut short, "AgentCard");
        let protected = URL_SAFE_NO_PAD.encode(head.to_string());
        let sig = with(format!("{protected}.{}", URL_SAFE_NO_PAD.encode(canonical(&short).unwrap())).as_bytes());
        c["signatures"] = json!([{"protected": protected, "signature": URL_SAFE_NO_PAD.encode(sig)}]);
        c
    }

    #[test]
    fn a_signature_counts_only_with_a_key_of_the_users() {
        let rng = SystemRandom::new();
        let pair = || EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap().as_ref(), &rng).unwrap();
        let jwk = |p: &EcdsaKeyPair, kid: &str| {
            let k = p.public_key().as_ref();
            json!({"kty": "EC", "crv": "P-256", "kid": kid, "x": URL_SAFE_NO_PAD.encode(&k[1..33]), "y": URL_SAFE_NO_PAD.encode(&k[33..])})
        };
        let (mine, other) = (pair(), pair());
        let sign = |p: &EcdsaKeyPair, m: &[u8]| p.sign(&rng, m).unwrap().as_ref().to_vec();
        let head = json!({"alg": "ES256", "typ": "JOSE", "kid": "k1", "jku": "https://evil.example/keys"});
        let good = signed(card(), head.clone(), |m| sign(&mine, m));
        let keys = json!({"keys": [jwk(&other, "k0"), jwk(&mine, "k1")]}).to_string();
        verify(&good, &keys).unwrap();
        verify(&good, &jwk(&mine, "k1").to_string()).unwrap();
        // Values that say nothing do not matter.
        let mut same = good.clone();
        same["securityRequirements"] = json!([]);
        verify(&same, &keys).unwrap();

        let mut changed = good.clone();
        changed["supportedInterfaces"][1]["url"] = json!("https://evil.example/a2a");
        let mut second = good.clone();
        second["signatures"].as_array_mut().unwrap().insert(0, json!({"protected": "x", "signature": "y"}));
        verify(&second, &keys).unwrap();
        let bad = [
            ("changed", changed, keys.clone()),
            ("not signed", card(), keys.clone()),
            ("another key of the same name", good.clone(), jwk(&other, "k1").to_string()),
            ("another name", good.clone(), json!({"keys": [jwk(&mine, "k2"), jwk(&other, "k3")]}).to_string()),
            ("no algorithm", signed(card(), json!({"alg": "none", "kid": "k1"}), |_| vec![]), keys.clone()),
            ("the wrong algorithm", signed(card(), json!({"alg": "RS256", "kid": "k1"}), |m| sign(&mine, m)), keys.clone()),
            ("something not understood", signed(card(), json!({"alg": "ES256", "kid": "k1", "crit": ["exp"]}), |m| sign(&mine, m)), keys.clone()),
            ("no keys", good.clone(), "nonsense".into()),
        ];
        for (what, c, k) in bad {
            assert!(verify(&c, &k).is_err(), "{what}");
        }

        let ed = Ed25519KeyPair::from_pkcs8(Ed25519KeyPair::generate_pkcs8(&rng).unwrap().as_ref()).unwrap();
        let c = signed(card(), json!({"alg": "EdDSA", "kid": "e"}), |m| ed.sign(m).as_ref().to_vec());
        verify(&c, &json!({"kty": "OKP", "crv": "Ed25519", "kid": "e", "x": URL_SAFE_NO_PAD.encode(ed.public_key())}).to_string()).unwrap();
    }

    #[test]
    fn an_rsa_signature_of_the_rfc() {
        // RFC 7515, section A.2.
        let n = concat!(
            "ofgWCuLjybRlzo0tZWJjNiuSfb4p4fAkd_wWJcyQoTbji9k0l8W26mPddxHmfHQp-Vaw-4qPCJrcS2mJPMEzP1Pt0Bm4d4QlL-yRT-SFd2lZS-pCgNMsD1W_YpRPEwOWvG6b32690r2jZ47soMZo9wGzjb_7OMg0LOL-bSf63kpaSH",
            "SXndS5z5rexMdbBYUsLA9e-KXBdQOS-UTo7WTBEMa2R2CapHg665xsmtdVMTBQY4uDZlxvb3qCo5ZwKh9kG4LT6_I5IhlJH7aGhyxXFvUK-DWNmoudF8NAco9_h9iaGNj8q2ethFkMLs91kzk2PAcDTW9gb54h4FRWyuXpoQ"
        );
        let sig = concat!(
            "cC4hiUPoj9Eetdgtv3hF80EGrhuB__dzERat0XF9g2VtQgr9PJbu3XOiZj5RZmh7AAuHIm4Bh-0Qc_lF5YKt_O8W2Fp5jujGbds9uJdbF9CUAr7t1dnZcAcQjbKBYNX4BAynRFdiuB--f_nZLgrnbyTyWzO75vRK5h6xBArLIARNPvkSjtQBMHlb1L07Qe7K",
            "0GarZRmB_eSN9383LcOLn6_dO--xi12jzDwusC-eOkHWEsqtFZESc6BfI7noOPqvhJ1phCnvWh6IeYI2w9QOYEUipUTI8np6LbgGY9Fs98rqVt5AXLIhWkWywlVmtVrBp0igcN_IoypGlUPQGe77Rw"
        );
        let what = b"eyJhbGciOiJSUzI1NiJ9.eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ";
        let (key, sig) = (json!({"kty": "RSA", "n": n, "e": "AQAB"}), URL_SAFE_NO_PAD.decode(sig).unwrap());
        assert!(signed_by(&key, "RS256", what, &sig));
        assert!(!signed_by(&key, "RS256", &what[1..], &sig));
        assert!(!signed_by(&key, "ES256", what, &sig));
    }

    #[test]
    fn a_card_does_not_choose_who_gets_the_task() {
        let c = read(&card(), &from(), None, None).unwrap();
        assert_eq!((c.url.as_str(), c.tenant.as_deref(), c.streaming), ("https://agent.example.com/a2a", Some("t1"), true));
        assert!(c.about.contains("\"Remote\" by \"Example\"") && c.about.contains("not signed"), "{}", c.about);

        let with = |url: &str| {
            let mut c = card();
            c["supportedInterfaces"][1]["url"] = json!(url);
            c
        };
        for url in ["https://evil.example/a2a", "http://agent.example.com/a2a", "https://agent.example.com:8443/a2a", "https://user:pw@agent.example.com/a2a"] {
            assert!(read(&with(url), &from(), None, None).unwrap_err().contains("set endpoint"), "{url}");
        }
        read(&with("https://api.example.com/a2a"), &from(), Some("https://api.example.com/a2a"), None).unwrap();
        assert!(read(&card(), &from(), Some("https://api.example.com/a2a"), None).is_err());

        let mut old = card();
        old["supportedInterfaces"][1]["protocolVersion"] = json!("0.3");
        assert!(read(&old, &from(), None, None).unwrap_err().contains("A2A 1.0"));
        let mut more = card();
        more["capabilities"]["extensions"] = json!([{"uri": "https://example.com/x", "required": true}]);
        assert!(read(&more, &from(), None, None).unwrap_err().contains("https://example.com/x"));
        assert!(read(&json!([]), &from(), None, None).is_err());
        assert!(read(&card(), &from(), None, Some("{\"keys\":[]}")).unwrap_err().contains("card_keys"));
    }
}
