//! Finds credentials and personal data in text (MSK-1, MSK-2).
//!
//! The text is cut into blocks at places that no finding can cross, and each block is looked at by
//! itself. Where the cuts are depends only on the text before them, so text that arrives in pieces
//! gives the same findings as the whole. No block is longer than [`MAX_RUN`] beyond its minimum, and
//! the patterns have no backtracking, so the time grows with the length of the text whatever it says.
//!
//! The forms of credentials are those that the services publish, as collected by gitleaks. The
//! check digits follow ISO 7812 (cards), ISO 13616 (IBAN) and the rules of each country.

use std::ops::Range;
use std::sync::OnceLock;

use base64::Engine as _;
use regex::{Captures, Regex};

/// What a form belongs to, for choosing them together.
pub const CREDENTIALS: &str = "credentials";

/// A form that is recognised: its name, its kind, and what it is in plain words.
pub struct Form {
    /// Name, as used in `config.toml` and in marks.
    pub name: &'static str,
    /// Kind, which chooses several forms at once.
    pub kind: &'static str,
    /// For people.
    pub says: &'static str,
}

const fn f(name: &'static str, kind: &'static str, says: &'static str) -> Form {
    Form { name, kind, says }
}

/// Every form. When two are found in the same place, the earlier one gives the name.
pub const FORMS: &[Form] = &[
    f("private-key", CREDENTIALS, "private key"),
    f("aws-key", CREDENTIALS, "AWS access key ID"),
    f("github-token", CREDENTIALS, "GitHub token"),
    f("gitlab-token", CREDENTIALS, "GitLab token"),
    f("slack-token", CREDENTIALS, "Slack token or webhook address"),
    f("stripe-key", CREDENTIALS, "Stripe key"),
    f("google-key", CREDENTIALS, "Google key"),
    f("model-key", CREDENTIALS, "key of a model provider"),
    f("package-token", CREDENTIALS, "token of a package registry"),
    f("service-token", CREDENTIALS, "token of another service"),
    f("jwt", CREDENTIALS, "JSON web token"),
    f("url-password", CREDENTIALS, "password in an address"),
    f("auth-header", CREDENTIALS, "value of an Authorization header"),
    f("assigned", CREDENTIALS, "value given to a password, secret or token"),
    f("iban", "bank_account", "bank account (IBAN)"),
    f("card", "card", "payment card number"),
    f("us-ssn", "national_id", "US social security number"),
    f("gb-nino", "national_id", "UK national insurance number"),
    f("in-aadhaar", "national_id", "Indian Aadhaar number"),
    f("br-cpf", "national_id", "Brazilian CPF"),
    f("ca-sin", "national_id", "Canadian social insurance number"),
    f("es-dni", "national_id", "Spanish DNI or NIE"),
    f("fr-nir", "national_id", "French social security number"),
    f("de-tax-id", "national_id", "German tax ID"),
    f("email", "email", "email address"),
    f("phone", "phone", "phone number"),
];

/// Every kind.
pub const KINDS: &[&str] = &[CREDENTIALS, "email", "phone", "card", "bank_account", "national_id"];

fn form(name: &str) -> usize {
    FORMS.iter().position(|f| f.name == name).expect("a form of the table")
}

/// Something found: where, and which form. Forms from [`FORMS`]`.len()` on are the user's own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Bytes of the text.
    pub at: Range<usize>,
    /// Index of the form.
    pub form: usize,
}

/// Which forms to look for.
#[derive(Clone, Debug, Default)]
pub struct Detector {
    wanted: Vec<bool>,
    own: Vec<Regex>,
}

/// Longest text without a place to cut it. What is longer is cut there all the same.
pub const MAX_RUN: usize = 16 * 1024;
/// How much is looked at together, at least, when all the text is there.
const BLOCK: usize = 8 * 1024;

impl Detector {
    /// Look for `forms`, by index, and for the user's own patterns. Those are looked for in each
    /// line by itself.
    pub fn new(forms: impl IntoIterator<Item = usize>, own: Vec<Regex>) -> Self {
        let mut wanted = vec![false; FORMS.len()];
        forms.into_iter().for_each(|i| wanted[i] = true);
        Detector { wanted, own }
    }

    /// Whether there is nothing to look for.
    pub fn is_empty(&self) -> bool {
        self.own.is_empty() && !self.wanted.contains(&true)
    }

    /// Everything in `text`, in order, without overlaps.
    pub fn find(&self, text: &str) -> Vec<Found> {
        let mut out = vec![];
        if self.is_empty() {
            return out;
        }
        let mut cuts = Cuts::new(!self.own.is_empty());
        let mut from = 0;
        while from < text.len() {
            let to = cuts.next(text, from + BLOCK).unwrap_or(text.len());
            self.block(text, from..to, &mut out);
            from = to;
        }
        out
    }

    /// Look at one block.
    fn block(&self, text: &str, at: Range<usize>, out: &mut Vec<Found>) {
        let base = at.start;
        let t = &text[at];
        let mut all: Vec<Found> = vec![];
        self.credentials(t, true, &mut all);
        self.personal(t, &mut all);
        for (i, re) in self.own.iter().enumerate() {
            let mut from = 0;
            for line in t.split_inclusive('\n') {
                let l = line.trim_end_matches(['\n', '\r']);
                all.extend(re.find_iter(l).filter(|m| !m.is_empty()).map(|m| Found { at: from + m.start()..from + m.end(), form: FORMS.len() + i }));
                from += line.len();
            }
        }
        all.sort_by_key(|f| (f.at.start, f.at.end));
        let first = out.len();
        for f in all {
            let f = Found { at: base + f.at.start..base + f.at.end, form: f.form };
            match out[first..].last_mut() {
                // `password@host` in an address is not an email address.
                Some(last) if f.at.start < last.at.end && FORMS.get(last.form).is_some_and(|l| l.name == "url-password") && FORMS.get(f.form).is_some_and(|f| f.name == "email") => {}
                Some(last) if f.at.start < last.at.end => {
                    last.at.end = last.at.end.max(f.at.end);
                    last.form = last.form.min(f.form);
                }
                _ => out.push(f),
            }
        }
    }

    fn wants(&self, name: &str) -> Option<usize> {
        let i = form(name);
        self.wanted[i].then_some(i)
    }

    fn credentials(&self, t: &str, decode: bool, out: &mut Vec<Found>) {
        let p = patterns();
        if let Some(form) = self.wants("private-key") {
            private_keys(t, |at| out.push(Found { at, form }));
        }
        for m in p.tokens.find_iter(t) {
            let Some((name, _, need)) = TOKENS.iter().zip(&p.each).find(|(_, re)| re.is_match(m.as_str())).map(|(t, _)| *t) else { continue };
            let form = form(name);
            // Names of kinds of SSH keys start like a key for a model.
            let ssh = m.as_str().starts_with("sk-ssh-") || m.as_str().starts_with("sk-ecdsa-");
            if self.wanted[form] && (!need || varied(m.as_str())) && !ssh && !made_up(m.as_str()) {
                out.push(Found { at: m.range(), form });
            }
        }
        let mut one = |name: &str, re: &Regex, ok: &dyn Fn(&Captures, &str) -> bool| {
            let Some(form) = self.wants(name) else { return };
            for c in re.captures_iter(t) {
                let v = c.name("v").expect("each has one");
                if ok(&c, &t[v.end()..]) {
                    out.push(Found { at: v.range(), form });
                }
            }
        };
        if t.contains("://") {
            one("url-password", &p.url, &|c, _| {
                let v = &c["v"];
                !v.starts_with(['$', '{', '<', '%', '*']) && !["password", "pass", "pwd", "secret"].contains(&v.to_ascii_lowercase().as_str()) && !made_up(v)
            });
        }
        one("auth-header", &p.bearer, &|c, _| varied(&c["v"]) && !made_up(&c["v"]));
        one("auth-header", &p.basic, &|c, _| unbase64(&c["v"]).is_some_and(|d| d.contains(':')));
        one("assigned", &p.assigned, &|c, after| {
            let quoted = c.name("q").is_some();
            let adjacent = &c["sep"] == "=";
            secret_value(&c["key"].to_ascii_lowercase(), &c["v"], quoted, adjacent, after.chars().next())
        });
        one("assigned", &p.flag, &|c, after| secret_value(&c["key"].to_ascii_lowercase(), &c["v"], c.name("q").is_some(), true, after.chars().next()));
        if !decode || !self.wanted.iter().zip(FORMS).any(|(w, f)| *w && f.kind == CREDENTIALS) {
            return;
        }
        // Text that was encoded as a whole, such as a Kubernetes secret or the output of `base64`.
        let mut inside = vec![];
        for m in p.base64.find_iter(t) {
            if let Some(text) = unbase64(m.as_str()) {
                inside.clear();
                self.credentials(&text, false, &mut inside);
                if let Some(form) = inside.iter().map(|f| f.form).min() {
                    out.push(Found { at: m.range(), form });
                }
            }
        }
    }

    fn personal(&self, t: &str, out: &mut Vec<Found>) {
        let p = patterns();
        // Whether it stands by itself, and is not part of a longer number or name.
        let alone = |before: &str, after: &str| {
            let near = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-'));
            let point = after.strip_prefix(['.', ',']).is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()));
            !near(before.chars().next_back()) && !before.ends_with('.') && !near(after.chars().next()) && !point
        };
        // Numbers in a table look like the groups of one number, so another number beside it speaks against it.
        let single = |m: &str, before: &str, after: &str| {
            let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
            let (b, a) = (before.trim_end_matches([' ', '\t']), after.trim_start_matches([' ', '\t']));
            !m.contains(' ') || !digit(b.chars().next_back()) && !digit(a.chars().next())
        };
        if let Some(form) = self.wants("card") {
            for m in p.card.find_iter(t) {
                if alone(&t[..m.start()], &t[m.end()..]) {
                    cards(m.as_str(), |at| out.push(Found { at: m.start() + at.start..m.start() + at.end, form }));
                }
            }
        }
        let mut one = |name: &str, re: &Regex, ok: &dyn Fn(&str, &str, &str) -> Option<usize>| {
            let Some(form) = self.wants(name) else { return };
            for m in re.find_iter(t) {
                if let Some(len) = ok(m.as_str(), &t[..m.start()], &t[m.end()..]) {
                    out.push(Found { at: m.start()..m.start() + len, form });
                }
            }
        };
        let whole = |ok: bool, m: &str| ok.then_some(m.len());
        one("iban", &p.iban, &|m, b, a| iban(m, a).filter(|_| alone(b, "")));
        one("us-ssn", &p.ssn, &|m, b, a| {
            let bad = m.starts_with("000") || m.starts_with("666") || m.starts_with('9') || &m[4..6] == "00" || m.ends_with("0000");
            whole(alone(b, a) && !bad, m)
        });
        one("gb-nino", &p.nino, &|m, b, a| whole(alone(b, a) && !["BG", "GB", "KN", "NK", "NT", "TN", "ZZ"].contains(&&m[..2]), m));
        one("in-aadhaar", &p.aadhaar, &|m, b, a| whole(alone(b, a) && single(m, b, a) && verhoeff(&digits(m)), m));
        one("br-cpf", &p.cpf, &|m, b, a| whole(alone(b, a) && cpf(&digits(m)), m));
        one("ca-sin", &p.sin, &|m, b, a| whole(alone(b, a) && single(m, b, a) && m.as_bytes()[3] == m.as_bytes()[7] && luhn(&digits(m)), m));
        one("es-dni", &p.dni, &|m, b, a| whole(alone(b, a) && dni(m), m));
        one("fr-nir", &p.nir, &|m, b, a| whole(alone(b, a) && single(m, b, a) && nir(m), m));
        one("de-tax-id", &p.tax, &|m, b, a| whole(alone(b, a) && single(m, b, a) && tax_id(&digits(m)), m));
        if t.contains('@') || t.contains("%40") {
            one("email", &p.email, &|m, _, _| whole(personal_address(m), m));
        }
        one("phone", &p.phone, &|m, b, a| {
            if !alone(b, a) || b.ends_with(['+', '(']) {
                return None;
            }
            // More numbers may follow it.
            let ends = m.match_indices(' ').map(|(i, _)| i).chain([m.len()]).take(20).collect::<Vec<_>>();
            ends.into_iter().rev().find(|e| {
                let n = digits(&m[..*e]).len();
                let plain = m[1..*e].bytes().all(|c| c.is_ascii_digit());
                n <= 15 && n >= if plain { 10 } else { 8 }
            })
        });
        one("phone", &p.phone_us, &|m, b, a| whole(alone(b, a) && !b.ends_with('+') && m.contains('(') == m.contains(')'), m));
    }
}

/// Finds in text that arrives in pieces what [`Detector::find`] finds in the whole.
#[derive(Debug)]
pub struct Pieces {
    held: String,
    cuts: Cuts,
}

impl Pieces {
    /// For one stream.
    pub fn new(d: &Detector) -> Self {
        Pieces { held: String::new(), cuts: Cuts::new(!d.own.is_empty()) }
    }

    /// What is kept back.
    pub fn held(&self) -> &str {
        &self.held
    }

    /// Add a piece, and get the text that is certain, with what was found in it.
    pub fn push(&mut self, d: &Detector, piece: &str) -> (String, Vec<Found>) {
        self.held.push_str(piece);
        let (mut found, mut from) = (vec![], 0);
        while let Some(cut) = self.cuts.next(&self.held, usize::MAX) {
            d.block(&self.held, from..cut, &mut found);
            from = cut;
        }
        let safe = self.cuts.start;
        d.block(&self.held, from..safe, &mut found);
        self.cuts.start = 0;
        self.cuts.at -= safe;
        self.cuts.key = self.cuts.key.map(|k| (k.0 - safe, k.1));
        (self.held.drain(..safe).collect(), found)
    }

    /// The text ended.
    pub fn finish(&mut self, d: &Detector) -> (String, Vec<Found>) {
        let text = std::mem::take(&mut self.held);
        let mut found = vec![];
        d.block(&text, 0..text.len(), &mut found);
        self.cuts = Cuts::new(self.cuts.lines);
        (text, found)
    }
}

/// Where the text can be cut: at white space, unless what stands before it could go on after it.
#[derive(Debug)]
struct Cuts {
    /// The last such place.
    start: usize,
    at: usize,
    /// Only at the end of a line.
    lines: bool,
    /// In a `-----BEGIN` block: where its name starts, and whether its end has begun.
    key: Option<(usize, bool)>,
}

impl Cuts {
    fn new(lines: bool) -> Self {
        Cuts { start: 0, at: 0, lines, key: None }
    }

    /// The next place from `least` on, or an earlier one where a run became too long.
    fn next(&mut self, text: &str, least: usize) -> Option<usize> {
        let b = text.as_bytes();
        while self.at < b.len() {
            let i = self.at;
            if i - self.start >= MAX_RUN && text.is_char_boundary(i) {
                (self.start, self.key) = (i, None);
                return Some(i);
            }
            self.at += 1;
            let c = b[i];
            if c == b'N' && b[self.start..=i].ends_with(b"-----BEGIN") {
                self.key = Some((i + 1, false));
            } else if let Some((from, ending)) = self.key {
                if !in_key(c) {
                    self.key = None;
                } else if c == b'-' && i >= from + 5 && b[from..=i].ends_with(b"-----") {
                    // The name is over, or all of it.
                    let name = &text[from..i];
                    if ending || !name.contains("PRIVATE KEY") {
                        self.key = None;
                    }
                } else if c == b'D' && b[from..=i].ends_with(b"-----END") {
                    self.key = Some((i + 1, true));
                }
            }
            if !c.is_ascii_whitespace() || self.key.is_some() || (c != b'\n' && (self.lines || goes_on(&b[self.start..i]))) {
                continue;
            }
            self.start = self.at;
            if self.start >= least {
                return Some(self.start);
            }
        }
        None
    }
}

/// Characters of a private key in PEM form, also inside quotes.
fn in_key(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c.is_ascii_whitespace() || b"+/=\\:,.\"'-".contains(&c)
}

/// Whether what follows a space may belong to what is before it: groups of digits, a name and its
/// value.
fn goes_on(before: &[u8]) -> bool {
    let n = before.len();
    let gap = before.iter().rev().take(GAP + 1).take_while(|c| c.is_ascii_whitespace()).count();
    if gap > GAP || gap == n {
        return false;
    }
    let back = |mut end: usize, most: usize, of: &[u8]| {
        for _ in 0..most {
            end -= usize::from(end > 0 && of.contains(&before[end - 1]));
        }
        end
    };
    let mut end = back(n - gap, 2, b"\"'`\\");
    if end > 0 && b":=>".contains(&before[end - 1]) {
        // `password = `: what counts is the name.
        end = back(back(back(end, 2, b":=>"), GAP, b" \t"), 2, b"\"'`\\");
        return named(&before[..end]);
    }
    let Some(last) = end.checked_sub(1).map(|i| before[i]) else { return false };
    if last.is_ascii_digit() || last.is_ascii_uppercase() || b")+".contains(&last) {
        return true;
    }
    named(&before[..end])
}

/// Whether the text ends with a word that a secret may follow.
fn named(before: &[u8]) -> bool {
    let tail = before[before.len().saturating_sub(18)..].to_ascii_lowercase();
    // `my password is …`
    let tail = tail.strip_suffix(b"is").map_or(&tail[..], |t| {
        let end = t.iter().rposition(|c| !b" \t\"'`\\".contains(c)).map_or(0, |i| i + 1);
        &t[..end]
    });
    ["pass", "password", "passwd", "passphrase", "pwd", "secret", "token", "key", "base", "bearer", "basic", "credential", "credentials"].iter().any(|k| tail.ends_with(k.as_bytes()))
}

/// Most spaces inside a finding.
const GAP: usize = 4;

/// Forms that start in a way of their own: the name, the pattern, and whether it must hold a letter
/// and a digit after its start, because words could look the same.
const TOKENS: &[(&str, &str, bool)] = &[
    ("aws-key", r"(?:A3T[A-Z0-9]|AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}", false),
    ("github-token", r"gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}", false),
    ("gitlab-token", r"gl(?:pat|dt|rt|rtr|cbt|ptt|ft|imt|agent|oas|soat|ffct)-[A-Za-z0-9_.-]{20,}|GR1348941[A-Za-z0-9_-]{20}", false),
    ("slack-token", r"xox[abeoprs][.-][A-Za-z0-9.-]{10,}|xapp-[0-9]-[A-Z0-9]+-[0-9]+-[a-z0-9]+|hooks\.slack\.com/(?:services|workflows|triggers)/[A-Za-z0-9+/]{30,}", false),
    ("stripe-key", r"[sr]k_(?:live|test|prod)_[A-Za-z0-9]{10,}", false),
    ("google-key", r"AIza[A-Za-z0-9_-]{35}|GOCSPX-[A-Za-z0-9_-]{28}|ya29\.[A-Za-z0-9_-]{20,}", false),
    ("model-key", r"sk-[A-Za-z0-9_-]{20,}|pplx-[A-Za-z0-9]{40,}|hf_[A-Za-z0-9]{34}|gsk_[A-Za-z0-9]{40,}|xai-[A-Za-z0-9]{60,}", true),
    ("package-token", r"npm_[A-Za-z0-9]{36}|pypi-[A-Za-z0-9_-]{50,}|rubygems_[a-f0-9]{48}|dckr_[po]at_[A-Za-z0-9_-]{27,}", false),
    ("service-token", r"SG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}|do[opr]_v1_[a-f0-9]{64}|dapi[a-f0-9]{32}|dp\.(?:pt|st|ct|sa|scim|audit)\.[A-Za-z0-9.]{40,}|hv[sbr]\.[A-Za-z0-9_-]{24,}|shp(?:at|ca|pa|ss)_[a-fA-F0-9]{32}|lin_api_[A-Za-z0-9]{40}|ntn_[A-Za-z0-9]{40,}|secret_[A-Za-z0-9]{43}|glsa_[A-Za-z0-9]{32}_[A-Fa-f0-9]{8}|glc_[A-Za-z0-9+/]{32,}={0,3}|PMAK-[a-f0-9]{24}-[a-f0-9]{34}|pul-[a-f0-9]{40}|ATATT3[A-Za-z0-9_=-]{100,}|sntry[su]_[A-Za-z0-9+/=_]{40,}|SK[0-9a-f]{32}|key-[0-9a-f]{32}|whsec_[A-Za-z0-9+/]{24,}={0,2}|AGE-SECRET-KEY-1[A-Z0-9]{58}|[0-9]{8,10}:AA[A-Za-z0-9_-]{33}|stp_[A-Za-z0-9_-]{40,}\.[A-Za-z0-9_-]{43}", false),
    ("jwt", r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}", false),
];

struct Patterns {
    tokens: Regex,
    each: Vec<Regex>,
    url: Regex,
    bearer: Regex,
    basic: Regex,
    assigned: Regex,
    flag: Regex,
    base64: Regex,
    iban: Regex,
    card: Regex,
    ssn: Regex,
    nino: Regex,
    aadhaar: Regex,
    cpf: Regex,
    sin: Regex,
    dni: Regex,
    nir: Regex,
    tax: Regex,
    email: Regex,
    phone: Regex,
    phone_us: Regex,
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| {
        let re = |s: &str| regex::RegexBuilder::new(s).size_limit(64 << 20).build().expect("a pattern of the table");
        const NAMES: &str = r"password|passwd|passphrase|pwd|secret|secret[_-]?key(?:[_-]?base)?|(?:private|api|access|account|auth|encryption|signing|master|shared)[_-]?key|token|credentials?";
        const VALUE: &str = r##"(?P<v>[^\s"'`\\<>{}()\[\],;&|]{8,})"##;
        Patterns {
            tokens: re(&format!(r"(?-u:\b)(?:{})", TOKENS.iter().map(|t| t.1).collect::<Vec<_>>().join("|"))),
            each: TOKENS.iter().map(|t| re(&format!("^(?:{})$", t.1))).collect(),
            url: re(r##"[A-Za-z][A-Za-z0-9+.-]{1,20}://[^\s/:@'"<>]*:(?P<v>[^\s/@'"<>]{3,})@"##),
            bearer: re(r"(?i:\bbearer)[ \t]{1,4}(?P<v>[A-Za-z0-9._~+/=-]{16,})"),
            basic: re(r"(?i:\bbasic)[ \t]{1,4}(?P<v>[A-Za-z0-9+/]{8,}={0,2})"),
            assigned: re(&format!(r##"(?i:(?P<key>{NAMES}))(?:\\?["'`])?(?P<sep>[ \t]{{0,4}}(?:=>|:=|=|:)[ \t]{{0,4}}|[ \t]{{1,4}}is:?[ \t]{{1,4}})(?P<q>\\?["'`])?{VALUE}"##)),
            flag: re(&format!(r##"--?[A-Za-z0-9-]*(?i:(?P<key>{NAMES}))[ \t]{{1,4}}(?P<q>["'])?{VALUE}"##)),
            base64: re(r"[A-Za-z0-9+/_-]{24,}={0,2}"),
            iban: re(r"[A-Z]{2}[0-9]{2} ?[A-Z0-9]{3,4}[A-Z0-9 ]{4,40}"),
            card: re(r"[0-9](?:[ -]?[0-9]){12,}"),
            ssn: re(r"[0-9]{3}-[0-9]{2}-[0-9]{4}"),
            nino: re(r"[A-CEGHJ-PR-TW-Z][A-CEGHJ-NPR-TW-Z] ?[0-9]{2} ?[0-9]{2} ?[0-9]{2} ?[A-D]"),
            aadhaar: re(r"[2-9][0-9]{3}(?: [0-9]{4} |-[0-9]{4}-)[0-9]{4}"),
            cpf: re(r"[0-9]{3}\.[0-9]{3}\.[0-9]{3}-[0-9]{2}"),
            sin: re(r"[1-79][0-9]{2}[ -][0-9]{3}[ -][0-9]{3}"),
            dni: re(r"(?:[0-9]{8}|[XYZ]-?[0-9]{7})-?[A-Z]"),
            nir: re(r"[12] ?[0-9]{2} ?[0-9]{2} ?(?:[0-9]{2}|2[AB]) ?[0-9]{3} ?[0-9]{3} ?[0-9]{2}"),
            tax: re(r"[1-9][0-9] [0-9]{3} [0-9]{3} [0-9]{3}"),
            email: re(r"[A-Za-z0-9._%+-]+(?:@|%40)(?:[A-Za-z0-9][A-Za-z0-9-]*\.)+[A-Za-z]{2,}"),
            phone: re(r"\+[1-9](?:(?:[ .-]|\)[ -]?| ?\()?[0-9]){6,}"),
            phone_us: re(r"\(?[2-9][0-9]{2}\)?[-. ][2-9][0-9]{2}[-. ][0-9]{4}"),
        }
    })
}

/// Private keys in PEM form. Written by hand, so that many beginnings without an end cost nothing.
fn private_keys(t: &str, mut found: impl FnMut(Range<usize>)) {
    const BEGIN: &str = "-----BEGIN";
    let mut from = 0;
    while let Some(i) = t[from..].find(BEGIN).map(|i| from + i) {
        let name = i + BEGIN.len();
        from = name;
        let Some(head) = t.as_bytes()[name..].iter().take(100).collect::<Vec<_>>().windows(5).position(|w| w.iter().all(|c| **c == b'-')) else { continue };
        let named = t.get(name..name + head).unwrap_or_default();
        if !named.contains("PRIVATE KEY") || !named.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || b" _-".contains(&c)) {
            continue;
        }
        let body = name + head + 5;
        let rest = &t[body..];
        let rest = &rest[..rest.find(BEGIN).unwrap_or(rest.len())];
        let rest = &rest[..rest.bytes().position(|c| !in_key(c)).unwrap_or(rest.len())];
        let end = rest.find("-----END").map(|e| match rest[e + 8..].find("-----") {
            Some(n) => e + 8 + n + 5,
            None => rest.len(),
        });
        // Without an end: as long as the words look like a key.
        let end = end.unwrap_or_else(|| {
            let (mut at, mut last) = (0, 0);
            for w in rest.split_inclusive(|c: char| c.is_ascii_whitespace()) {
                let word = w.trim_matches(|c: char| c.is_ascii_whitespace() || "\"',\\".contains(c));
                if !word.is_empty() {
                    if word.len() < 16 && last > 0 && !word.ends_with('=') || word.len() < 16 && last == 0 {
                        break;
                    }
                    last = at + w.trim_end().len();
                }
                at += w.len();
            }
            last
        });
        if rest[..end].bytes().filter(u8::is_ascii_alphanumeric).count() >= 40 {
            found(i..body + end);
            from = body + end;
        }
    }
}

fn unbase64(s: &str) -> Option<String> {
    use base64::alphabet::{STANDARD, URL_SAFE};
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    let how = GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true);
    let table = if s.contains(['-', '_']) { &URL_SAFE } else { &STANDARD };
    let decode = |s: &str| GeneralPurpose::new(table, how).decode(s).ok();
    let printable = |b: &[u8]| b.iter().all(|c| !c.is_ascii_control() || c.is_ascii_whitespace());
    let s = s.trim_end_matches('=');
    // One character too many cannot be decoded; it belongs to something else.
    let s = if s.len() % 4 == 1 { &s[..s.len() - 1] } else { s };
    // Most long words are not text, which their start tells.
    if !printable(&decode(&s[..s.len().min(24) / 4 * 4])?) {
        return None;
    }
    String::from_utf8(decode(s)?).ok().filter(|t| printable(t.as_bytes()))
}

/// Whether it holds a digit and a letter.
fn varied(s: &str) -> bool {
    s.bytes().any(|c| c.is_ascii_digit()) && s.bytes().any(|c| c.is_ascii_alphabetic())
}

/// Whether it is only there to show where a value goes.
fn made_up(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    if ["example", "changeme", "change-me", "change_me", "placeholder", "redacted", "your", "xxxx", "****", "....", "dummy"].iter().any(|w| low.contains(w)) {
        return true;
    }
    let mut run = 0;
    let mut last = 0;
    low.bytes().any(|c| {
        run = if c == last { run + 1 } else { 1 };
        last = c;
        run >= 8
    })
}

/// Whether the value given to something that is called a password, secret or token looks like one,
/// and not like code that names it.
fn secret_value(key: &str, v: &str, quoted: bool, adjacent: bool, next: Option<char>) -> bool {
    let low = v.to_ascii_lowercase();
    if made_up(v) || v.starts_with(['$', '%', '@', '/', '~', '.', '*', '#', '!', '=', '-', ':']) || v.contains("://") || v.contains("::") {
        return false;
    }
    let ends = match next {
        None => true,
        Some(c) => c.is_whitespace() || "\"'`&\\".contains(c),
    };
    let plain = v.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c));
    let named = ["password", "passwd", "secret", "token", "credential"].iter().any(|w| low.contains(w));
    let (digit, letter) = (v.bytes().any(|c| c.is_ascii_digit()), v.bytes().any(|c| c.is_ascii_alphabetic()));
    if !quoted {
        // A call, a type or an expression.
        if !ends && !(adjacent && next == Some(';')) {
            return false;
        }
        let word = |p: &str| p.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
        let digits = v.bytes().filter(u8::is_ascii_digit).count();
        if v.contains('.') && plain && v.split('.').all(word) && digits < 4 || v.contains('_') && plain && word(v) && digits < 3 {
            return false;
        }
    }
    match (digit, letter) {
        (true, true) => !(named && v.contains(['-', '_']) && v.bytes().filter(u8::is_ascii_digit).count() < 3),
        (true, false) => (quoted || adjacent) && key.starts_with('p') && key != "private_key" && !v.contains(['.', ':']),
        (false, _) if named => false,
        (false, _) => {
            let strong = v.contains(['!', '#', '$', '%', '^', '*', '?', '~']) && v.bytes().filter(u8::is_ascii_alphabetic).count() >= 5;
            quoted && strong || !quoted && adjacent && ends && v.bytes().all(|c| c.is_ascii_alphanumeric())
        }
    }
}

/// Addresses that belong to nobody, or to a program.
fn personal_address(m: &str) -> bool {
    let low = m.to_ascii_lowercase().replace("%40", "@");
    let Some((user, host)) = low.split_once('@') else { return false };
    let reserved = |h: &str| ["example.com", "example.org", "example.net"].iter().any(|e| h == *e || h.ends_with(&format!(".{e}")));
    let top = host.rsplit('.').next().unwrap_or_default();
    // `logo@2x.png` is a file.
    let file = host.split('.').next().is_some_and(|l| l.len() <= 3 && l.ends_with('x') && l.as_bytes()[0].is_ascii_digit());
    !(reserved(host) || ["example", "test", "invalid", "localhost", "local"].contains(&top) || file || ["git", "noreply", "no-reply", "user"].contains(&user) || user.ends_with("noreply"))
}

fn digits(s: &str) -> Vec<u32> {
    s.bytes().filter(u8::is_ascii_digit).map(|c| u32::from(c - b'0')).collect()
}

/// ISO/IEC 7812-1, annex B.
fn luhn(d: &[u32]) -> bool {
    let sum: u32 = d.iter().rev().enumerate().map(|(i, n)| if i % 2 == 0 { *n } else if *n > 4 { n * 2 - 9 } else { n * 2 }).sum();
    sum.is_multiple_of(10) && d.iter().any(|n| n != &d[0])
}

/// Card numbers in a run of digits, which may hold other numbers before and after them.
fn cards(m: &str, mut found: impl FnMut(Range<usize>)) {
    let starts: Vec<usize> = std::iter::once(0).chain(m.match_indices([' ', '-']).map(|(i, _)| i + 1)).collect();
    let mut i = 0;
    while i < starts.len() {
        let ends = (i..starts.len().min(i + 5)).rev().map(|j| starts.get(j + 1).map_or(m.len(), |s| s - 1));
        match ends.map(|e| starts[i]..e).find(|r| r.len() <= 23 && card(&m[r.clone()])) {
            Some(r) => {
                i = starts.partition_point(|s| *s < r.end);
                found(r);
            }
            None => i += 1,
        }
    }
}

fn card(m: &str) -> bool {
    let d = digits(m);
    if d.len() < 13 {
        return false;
    }
    let first = |n: usize| d[..n].iter().fold(0, |a, x| a * 10 + x);
    let fits = match (first(2), d.len()) {
        (40..=49, 13 | 16 | 19) => true,
        (51..=55, 16) => true,
        (22..=27, 16) => (2221..=2720).contains(&first(4)),
        (34 | 37, 15) => true,
        (30 | 36 | 38 | 39, 14..=19) => true,
        (35, 16..=19) => (3528..=3589).contains(&first(4)),
        (60 | 62 | 64 | 65 | 81, 16..=19) => true,
        (50 | 56..=59 | 61 | 63 | 66..=69, 13..=19) => true,
        _ => false,
    };
    // In groups as on a card, or without any.
    let groups: Vec<usize> = m.split([' ', '-']).map(str::len).collect();
    // Long numbers without groups are nearly always something else, such as a time or a random number.
    let grouped = groups.len() == 1 && d.len() <= 16 || groups == [4, 6, 5] || groups == [4, 6, 4] || groups[..groups.len() - 1].iter().all(|n| *n == 4) && groups.last().is_some_and(|n| *n <= 4);
    fits && grouped && luhn(&d)
}

/// Lengths in the IBAN registry of SWIFT, release 101.
const IBANS: &str = "AD24 AE23 AL28 AT20 AZ28 BA20 BE16 BG22 BH22 BI27 BR29 BY28 CH21 CR22 CY28 CZ24 DE22 DJ27 DK18 DO28 EE20 EG29 ES24 FI18 FK18 FO18 FR27 GB22 GE22 GI23 GL18 GR27 GT28 HN28 HR21 HU28 IE22 IL23 IQ23 IS26 IT27 JO30 KW30 KZ20 LB28 LC32 LI21 LT20 LU20 LV21 LY25 MC27 MD24 ME22 MK19 MN20 MR27 MT31 MU30 NI28 NL18 NO15 OM23 PK24 PL28 PS29 PT25 QA29 RO24 RS22 RU33 SA24 SC31 SD18 SE24 SI19 SK24 SM27 SO23 ST25 SV28 TL23 TN24 TR26 UA29 VA22 VG24 XK20 YE30";

/// How much of `m` is an IBAN: ISO 7064, mod 97-10.
fn iban(m: &str, after: &str) -> Option<usize> {
    let want: usize = IBANS.split(' ').find(|c| c[..2] == m[..2])?[2..].parse().ok()?;
    let mut len = 0;
    let mut all = String::new();
    for c in m.chars() {
        if all.len() == want {
            break;
        }
        len += 1;
        if c != ' ' {
            all.push(c);
        }
    }
    let next = m[len..].chars().next().or(after.chars().next().filter(|_| len == m.len()));
    if all.len() != want || next.is_some_and(|c| c.is_alphanumeric()) {
        return None;
    }
    let rest = all[4..].chars().chain(all[..4].chars()).fold(0u32, |r, c| {
        let n = c.to_digit(36).unwrap_or(0);
        (if n > 9 { r * 100 } else { r * 10 } + n) % 97
    });
    (rest == 1).then_some(len)
}

/// The check digit of an Aadhaar number.
fn verhoeff(d: &[u32]) -> bool {
    const P: [u32; 10] = [1, 5, 7, 6, 2, 8, 3, 0, 9, 4];
    let mul = |a: u32, b: u32| match (a < 5, b < 5) {
        (true, true) => (a + b) % 5,
        (true, false) => (a + b - 5) % 5 + 5,
        (false, true) => (a - b) % 5 + 5,
        (false, false) => (a + 5 - b) % 5,
    };
    let sum = d.iter().rev().enumerate().fold(0, |c, (i, n)| mul(c, (0..i % 8).fold(*n, |n, _| P[n as usize])));
    sum == 0 && !d.iter().eq(d.iter().rev())
}

fn cpf(d: &[u32]) -> bool {
    let sum = |n: usize| (0..n).map(|i| (n as u32 + 1 - i as u32) * d[i]).sum::<u32>();
    let check = |s: u32| (11 - s % 11) % 11 % 10;
    d.len() == 11 && d.iter().any(|n| *n != d[0]) && check(sum(9)) == d[9] && check(sum(10)) == d[10]
}

fn dni(m: &str) -> bool {
    let c: String = m.chars().filter(|c| *c != '-').collect();
    let (n, letter) = c.split_at(8);
    let n = n.replacen('X', "0", 1).replacen('Y', "1", 1).replacen('Z', "2", 1);
    n.parse::<usize>().is_ok_and(|n| n > 0 && b"TRWAGMYFPDXBNJZSQVHLCKE"[n % 23] == letter.as_bytes()[0])
}

fn nir(m: &str) -> bool {
    let c: String = m.chars().filter(|c| *c != ' ').collect::<String>();
    let month = c[3..5].parse().unwrap_or(0);
    let n = c.replacen("2A", "19", usize::from(&c[5..7] == "2A")).replacen("2B", "18", usize::from(&c[5..7] == "2B"));
    let (Ok(n), Ok(key)) = (n[..13].parse::<u64>(), n[13..].parse::<u64>()) else { return false };
    (matches!(month, 1..=12 | 20..=42 | 50..=99)) && key == 97 - n % 97
}

/// ISO 7064, mod 11,10.
fn tax_id(d: &[u32]) -> bool {
    let mut count = [0; 10];
    d[..10].iter().for_each(|n| count[*n as usize] += 1);
    let twice = count.iter().filter(|c| **c > 1).count();
    let p = d[..10].iter().fold(10, |p, n| {
        let s = (p + n) % 10;
        (if s == 0 { 10 } else { s }) * 2 % 11
    });
    twice == 1 && count.iter().all(|c| *c <= 3) && (11 - p) % 10 == d[10]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In halves, so that no scan of this file takes it for the start of a key.
    const KEY: &str = concat!("-----BEGIN PRI", "VATE KEY-----");

    fn all() -> Detector {
        Detector::new(0..FORMS.len(), vec![])
    }

    /// The names of what is found, with the text.
    fn found(t: &str) -> Vec<(&'static str, &str)> {
        all().find(t).into_iter().map(|f| (FORMS[f.form].name, &t[f.at])).collect()
    }

    /// A made-up token of `n` characters.
    fn random(n: usize) -> String {
        "a7Kq2ZxW9mB4tR8vL3nH6pJ1".chars().cycle().take(n).collect()
    }

    /// Every value here is made up, and put together so that no scan takes it for a real one.
    fn credentials() -> Vec<(&'static str, String)> {
        let r = random;
        let hex = |n: usize| "3f9a0c81d2e47b65".chars().cycle().take(n).collect::<String>();
        let join = |p: &str, v: String| format!("{p}{v}");
        vec![
            ("aws-key", join("AK", "IAZ2J4K6M8Q3S5U7W9".into())),
            ("github-token", join("gh", format!("p_{}", r(36)))),
            ("github-token", join("github", format!("_pat_{}", r(82)))),
            ("gitlab-token", join("gl", format!("pat-{}", r(20)))),
            ("slack-token", join("xo", format!("xb-123456789012-123456789012-{}", r(24)))),
            ("stripe-key", join("sk", format!("_live_{}", r(24)))),
            ("google-key", join("AI", format!("za{}", r(35)))),
            ("model-key", join("sk", format!("-ant-api03-{}", r(93)))),
            ("model-key", join("sk", format!("-proj-{}", r(48)))),
            ("package-token", join("np", format!("m_{}", r(36)))),
            ("package-token", join("py", format!("pi-{}", r(80)))),
            ("service-token", join("SG", format!(".{}.{}", r(22), r(43)))),
            ("service-token", join("dop", format!("_v1_{}", hex(64)))),
            ("service-token", join("hv", format!("s.{}", r(95)))),
            ("jwt", join("ey", format!("J{}.eyJ{}.{}", r(20), r(40), r(43)))),
        ]
    }

    #[test]
    fn the_published_forms_of_credentials_are_found_whole() {
        for (name, v) in credentials() {
            for t in [v.clone(), format!("see {v}, then"), format!("{{\"a\":\"{v}\"}}"), format!("X={v}\nY=1"), format!("<{v}>")] {
                assert_eq!(found(&t), [(name, v.as_str())], "{t}");
            }
        }
        let body = format!("{}\n", random(64)).repeat(5);
        for (kind, eol) in [("RSA PRIVATE KEY", "\n"), ("OPENSSH PRIVATE KEY", "\\n"), ("PGP PRIVATE KEY BLOCK", "\r\n")] {
            let key = format!("-----BEGIN {kind}-----\n{body}-----END {kind}-----").replace('\n', eol);
            assert_eq!(found(&format!("a\n{key}\nb")), [("private-key", key.as_str())]);
            let cut = &key[..200];
            assert_eq!(found(&format!("a\n{cut} (and more)")), [("private-key", cut)]);
        }
    }

    #[test]
    fn a_value_is_found_by_what_it_is_called() {
        for (t, v) in [
            ("password=abcdefghij", "abcdefghij"),
            ("DB_PASSWORD=hunter22tiger", "hunter22tiger"),
            ("db_password: \"q8!pLm2zR\"", "q8!pLm2zR"),
            ("{\"client_secret\": \"9f8e7d6c5b4a\"}", "9f8e7d6c5b4a"),
            ("{\\\"api_key\\\": \\\"9f8e7d6c5b4a\\\"}", "9f8e7d6c5b4a"),
            ("aws_secret_access_key = wJa1rXUt9nFEMI7K7MDENG", "wJa1rXUt9nFEMI7K7MDENG"),
            ("login --password hunter22tiger now", "hunter22tiger"),
            ("Authorization: Bearer a1b2c3d4e5f6g7h8", "a1b2c3d4e5f6g7h8"),
            ("postgres://app:s3cr3tpw@db.internal/x", "s3cr3tpw"),
            ("https://h/?token=ab12cd34ef&x=1", "ab12cd34ef"),
        ] {
            assert_eq!(found(t).iter().map(|f| f.1).collect::<Vec<_>>(), [v], "{t}");
        }
    }

    #[test]
    fn code_hashes_and_ids_are_left_alone() {
        for t in [
            "let password = read_password()?;",
            "fn login(password: String, token: Option<SecretString>) {}",
            "password: SecretString,",
            "token = os.environ[\"API_TOKEN\"]",
            "api_key = process.env.API_KEY_V2",
            "const token = config.auth.token2;",
            "password=${DB_PASSWORD}",
            "PASSWORD=$OTHER_PASSWORD1",
            "\"password\": \"your-password-1\"",
            "secret_name: my-app-secret-v2",
            "tokenizer = AutoTokenizer.from_pretrained(name)",
            "max_tokens: 16000000",
            "token_type=\"access_token\"",
            "checksum = \"3f9a0c81d2e47b653f9a0c81d2e47b653f9a0c81d2e47b653f9a0c81d2e47b65\"",
            "\"integrity\": \"sha512-3f9a0c81d2e47b653f9a0c81d2e47b65aaBBccDDeeFFgg11223344==\"",
            "commit 84462b5f0c1d2e3f4a5b6c7d8e9f0a1b2c3d4e5f",
            "id: 123e4567-e89b-12d3-a456-426614174000",
            "class=\"sk-loading-indicator-wrapper-large\"",
            concat!("grep -n '-----BEGIN RSA PRI", "VATE KEY-----' src"),
            "git@github.com:a/b.git and logo@2x.png and me@example.com",
            "1766793600000 2025-12-27 10:15:30 127.0.0.1 1.23.456.7890",
            "basic understanding of bearer authentication-schemes",
            "+1234567 -7654321",
            "sk-ssh-ed25519-cert-v01 at openssh",
            "WX 123 ; B 91 123 456 782 ;",
            "seed = 4337234444626115331",
        ] {
            assert_eq!(found(t), [], "{t}");
        }
    }

    #[test]
    fn personal_data_is_found_and_its_check_digits_are_checked() {
        for (name, good, bad) in [
            ("card", "4111 1111 1111 1111", "4111 1111 1111 1112"),
            ("card", "378282246310005", "378282246310006"),
            ("card", "5555-5555-5555-4444", "5555-5555-5555-4445"),
            ("iban", "GB82 WEST 1234 5698 7654 32", "GB82 WEST 1234 5698 7654 33"),
            ("iban", "DE89370400440532013000", "DE89370400440532013001"),
            ("in-aadhaar", "2341 2341 2346", "2341 2341 2347"),
            ("br-cpf", "390.533.447-05", "390.533.447-06"),
            ("ca-sin", "123-456-782", "123-456-783"),
            ("es-dni", "54362315K", "54362315Z"),
            ("es-dni", "X2482300W", "X2482300A"),
            ("fr-nir", "2 95 10 99 126 111 93", "2 95 10 99 126 111 99"),
            ("de-tax-id", "36 574 261 809", "36 574 261 890"),
            ("us-ssn", "536-90-4399", "666-90-4399"),
            ("gb-nino", "AB 12 34 56 C", "BG 12 34 56 C"),
            ("email", "ann.b+c@mail.corp.org", "ann@corp"),
            ("email", "ann%40corp.org", "ann%41corp.org"),
            ("phone", "+44 20 7946 0958", "+44 20"),
            ("phone", "(415) 555-0132", "415 555"),
        ] {
            for t in [good.to_string(), format!("is {good}."), format!("\"{good}\", 2"), format!("on 12: {good} in 2027")] {
                assert!(found(&t).contains(&(name, good)) || name == "phone" && !found(&t).is_empty(), "{t}: {:?}", found(&t));
            }
            assert!(found(&format!("is {bad}.")).iter().all(|f| f.0 != name), "{bad}");
        }
        assert_eq!(found("4111 1111 1111 1111 123 12/27"), [("card", "4111 1111 1111 1111")]);
    }

    /// How much of made-up text in the ways people and programs write it is found, and what is not
    /// (MSK-1). The numbers stand in `docs/masking.md`.
    #[test]
    fn what_is_missed_is_known() {
        let pw = "q8!pLm2zR";
        let hits = [
            format!("DB_PASS_WORD: x\nDB_PASSWORD={pw}"),
            format!("  password: {pw}\n  user: app"),
            format!("export API_TOKEN='{pw}'"),
            format!("<add key=\"x\" password=\"{pw}\"/>"),
            format!("mysql --user app --password={pw} db"),
            format!("Server=db;User Id=app;Password={pw};"),
            format!("{{\"accessToken\":\"{}\"}}", random(30)),
            format!("curl -H 'Authorization: Bearer {}'", random(40)),
            format!("curl -H 'X-Api-Key: {}'", random(32)),
            format!("aws_secret_access_key = {}", random(40)),
            format!("redis://:{}@cache:6379/0", random(12)),
            format!("client-secret: {}", random(24)),
            format!("My password is: {pw}"),
            format!("the token is {} now", random(12)),
            "Write to ann.miller@corp-mail.org.".into(),
            "Ann Miller <ann.miller@corp-mail.org>".into(),
            "Call +1 415 555 0132 or 415-555-0199".into(),
            "Tel. +49 30 901820".into(),
            "Card 4111-1111-1111-1111, 12/27, 123".into(),
            "IBAN: DE89 3704 0044 0532 0130 00".into(),
            "SSN 536-90-4399".into(),
        ];
        let misses = [
            // No name, no form of its own, or words between the name and the value.
            format!("use {pw} to log in"),
            format!("sshpass -p {pw} ssh host"),
            format!("curl -u {}:{pw} https://h", "app"),
            format!("machine h login app password {pw}"),
            // Short, of words, or with spaces.
            "password: hunter2".into(),
            "password=correct-horse-battery".into(),
            "password = \"two words and 1\"".into(),
            // Without its groups or its country, and without a check digit there is.
            "Tel. 030 901820".into(),
            "SIN 123456782".into(),
            "SSN 536904399".into(),
            "Account 12345678, sort code 20-00-00".into(),
            "Ann Miller, 5 Mill Lane, born 1980-02-29".into(),
            // Changed on the way.
            random(40).chars().rev().collect(),
            "ann.miller (at) corp-mail.org".into(),
        ];
        let missed: Vec<_> = hits.iter().filter(|t| found(t).is_empty()).collect();
        assert!(missed.is_empty(), "{missed:?}");
        let more: Vec<_> = misses.iter().filter(|t| !found(t).is_empty()).collect();
        assert!(more.is_empty(), "found by now, so say so in the documentation: {more:?}");
    }

    #[test]
    fn credentials_inside_encoded_text_are_found() {
        use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
        for (_, v) in credentials() {
            for e in [STANDARD.encode(format!("user: x\nkey: {v}\n")), URL_SAFE_NO_PAD.encode(&v)] {
                let t = format!("data: {e}");
                assert_eq!(found(&t).iter().map(|f| f.1).collect::<Vec<_>>(), [e.as_str()], "{v}");
            }
        }
    }

    /// However the text is cut up, the same is found.
    #[test]
    fn pieces_give_what_the_whole_gives() {
        let mut parts: Vec<String> = credentials().into_iter().map(|c| c.1).collect();
        parts.extend(
            ["password", "token", " is ", "=", ": ", " ", " ", "\n", "\"", "'", "hunter22tiger", "4111 1111 1111 1111", "GB82 WEST 1234 5698 7654 32", "+44 20 7946 0958", "ann@corp.org", "536-90-4399", "日本", "12", "Bearer ", "a", "-", "blue heron", "     ", "\\"]
                .map(String::from),
        );
        parts.push(format!("{KEY}\n{}\n{}", random(64), KEY.replace("BEGIN", "END")));
        parts.push(format!("{KEY}\n{}", random(64)));
        parts.push("x".repeat(MAX_RUN - 20));
        let mut seed = 11u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for d in [all(), Detector::new(0..FORMS.len(), vec![Regex::new("(?i)blue heron|a.*z").unwrap()])] {
            for _ in 0..4000 {
                let text: String = (0..next(12) + 1).map(|_| parts[next(parts.len())].as_str()).collect();
                let most = if text.len() > 5000 { 9000 } else { 9 };
                let mut p = Pieces::new(&d);
                let (mut got, mut out) = (vec![], String::new());
                let mut left = text.as_str();
                let mut take = |(t, f): (String, Vec<Found>)| {
                    got.extend(f.into_iter().map(|f| Found { at: out.len() + f.at.start..out.len() + f.at.end, ..f }));
                    out.push_str(&t);
                };
                while !left.is_empty() {
                    let mut n = (next(most) + 1).min(left.len());
                    while !left.is_char_boundary(n) {
                        n += 1;
                    }
                    take(p.push(&d, &left[..n]));
                    assert!(p.held.len() <= MAX_RUN + 4);
                    left = &left[n..];
                }
                take(p.finish(&d));
                assert_eq!(out, text);
                assert_eq!(got, d.find(&text), "{text:?}");
            }
        }
    }

    /// Text made to be slow is not: the time per byte stays within a bound.
    #[test]
    fn hostile_text_takes_time_that_grows_with_its_length() {
        let bait = [
            KEY, "eyJaaaaaaaaaaa-", "eyJaaaaaaaaaaa.", "a://a:", "4 ", "4111", "password", "password=", "a@a.", "A1 ", "GB82 ", "+1 ", "-", "sk-", "aGVsbG8g", " ", "\\\"", "eyJaaaaaaaaaaa-sk-aaaaaaaaaaaaaaaaaaa1-",
        ];
        for b in bait {
            let text = b.repeat(400_000 / b.len());
            let start = std::time::Instant::now();
            all().find(&text);
            assert!(start.elapsed().as_secs_f32() < 30.0, "{b:?}: {:?}", start.elapsed());
        }
    }
}
