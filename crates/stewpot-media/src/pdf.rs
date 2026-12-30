//! The text of a PDF (ATT-3).
//!
//! A PDF from a stranger is hostile input, and only its words are needed. So this reads little, and
//! has a budget for all it does: bytes looked at, values kept, bytes unpacked, text written. When
//! one is used up, it stops and says so. Nesting is limited where a function calls itself, and
//! references are followed a fixed number of times.
//!
//! The file is read from the front to the back and not by its own table of contents, which can be
//! wrong, or lie. Of two objects with one number the later counts, as in a file that was changed.
//! Where the table names another one than was read here, that is said: a model's own reader may go by it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

/// Most pages of one PDF.
pub const MAX_PAGES: usize = 100;
/// Most text that is taken out, in bytes.
pub const MAX_TEXT: usize = 400_000;
/// Bytes that may be looked at, some of them more than once.
const WORK: usize = 300_000_000;
/// Values that may be kept.
const VALUES: usize = 1_500_000;
/// Bytes that may come out of packed parts, together and of one.
const UNPACKED: usize = 128 << 20;
const UNPACKED_ONE: usize = 24 << 20;
/// Lists in lists.
const DEPTH: usize = 32;
/// Values that one operator of a page may have.
const ARGS: usize = 200_000;
/// Drawings in drawings.
const FORMS: usize = 8;
/// Most characters that one entry of a font can name.
const CHARS: usize = 70_000;

/// What a PDF holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pdf {
    /// How many pages it has.
    pub pages: usize,
    /// Its text, page by page. Empty for a scan.
    pub text: String,
    /// It has pictures, or a page without text. What can be read there is not in the text.
    pub pictures: bool,
    /// False when there is more text than was taken, some that could not be read, or when another
    /// program may see another text.
    pub complete: bool,
}

/// Read a PDF. The error is for the user.
pub fn read(b: &[u8]) -> Result<Pdf, String> {
    let mut r = Reader { b, budget: Budget { work: WORK, values: VALUES, unpacked: UNPACKED }, objects: HashMap::new(), root: None, encrypted: false, places: HashMap::new(), doubtful: false };
    r.load().map_err(why)?;
    if r.encrypted {
        return Err("the PDF is encrypted; save it without a password first".into());
    }
    let pages = r.pages().map_err(why)?;
    if pages.is_empty() {
        return Err("the PDF is damaged: no pages were found".into());
    }
    if pages.len() > MAX_PAGES {
        return Err(format!("the PDF has {} pages, and {MAX_PAGES} are the most; attach a part of it", pages.len()));
    }
    let mut w = Writer { out: String::new(), fonts: HashMap::new(), last: None, known: 0, unknown: 0, in_a_row: 0, unnamed: false, missing: false, pictures: false };
    let mut cut = false;
    for (i, p) in pages.iter().enumerate() {
        if i > 0 {
            w.out.push_str(&format!("\n\n[Page {}]\n", i + 1));
        }
        w.last = None;
        let before = w.known;
        match r.page(p, &mut w) {
            // A page without text is a picture, or letters that are drawn as lines.
            Ok(()) => w.pictures |= w.known == before,
            // What was read so far is of use, as long as it is said that there is more.
            Err(Stop::Full) => {
                cut = true;
                break;
            }
            Err(e) => return Err(why(e)),
        }
    }
    let read = w.out.lines().any(|l| !l.trim().is_empty() && !l.starts_with("[Page "));
    Ok(Pdf { pages: pages.len(), text: if read { w.out.trim().to_string() } else { String::new() }, pictures: w.pictures, complete: !cut && !r.doubtful && !w.missing && !w.unnamed && w.unknown * 20 <= w.known + w.unknown })
}

/// Why reading ends early.
enum Stop {
    /// Enough text.
    Full,
    /// A budget is used up.
    Budget,
}

fn why(_: Stop) -> String {
    "the PDF takes too much work to read; print it to a new PDF, or attach a part of it".into()
}

type Res<T> = Result<T, Stop>;

struct Budget {
    work: usize,
    values: usize,
    unpacked: usize,
}

fn take(from: &mut usize, n: usize) -> Res<()> {
    *from = from.checked_sub(n).ok_or(Stop::Budget)?;
    Ok(())
}

type Dict = BTreeMap<Vec<u8>, Obj>;

#[derive(Clone, Debug)]
enum Obj {
    Null,
    Num(f64),
    // Shared, so that a value that many places refer to is there once.
    Str(Rc<Vec<u8>>),
    Name(Rc<Vec<u8>>),
    List(Rc<Vec<Obj>>),
    Dict(Rc<Dict>),
    Ref(u32),
    /// Its dictionary, and where its packed bytes are in the file.
    Stream(Rc<Dict>, usize, usize),
}

impl Obj {
    fn num(&self) -> Option<f64> {
        if let Obj::Num(n) = self { Some(*n) } else { None }
    }
    fn name(&self) -> Option<&[u8]> {
        if let Obj::Name(n) = self { Some(n) } else { None }
    }
    fn dict(&self) -> Option<&Rc<Dict>> {
        match self {
            Obj::Dict(d) | Obj::Stream(d, ..) => Some(d),
            _ => None,
        }
    }
}

// ------------------------------------------------------------------ the notation

fn blank(c: u8) -> bool {
    matches!(c, 0 | 9 | 10 | 12 | 13 | 32)
}

fn ends(c: u8) -> bool {
    blank(c) || b"()<>[]{}/%".contains(&c)
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

#[derive(Debug)]
enum Token {
    Obj(Obj),
    /// `[`, `]`, `<<`, `>>`.
    Open,
    Close,
    DictOpen,
    DictClose,
    Word(Vec<u8>),
}

struct Lexer<'a> {
    b: &'a [u8],
    at: usize,
}

impl Lexer<'_> {
    fn token(&mut self, budget: &mut Budget) -> Res<Option<Token>> {
        let from = self.at;
        let t = self.next();
        take(&mut budget.work, self.at - from + 1)?;
        Ok(t)
    }

    fn next(&mut self) -> Option<Token> {
        let b = self.b;
        loop {
            match *b.get(self.at)? {
                c if blank(c) => self.at += 1,
                b'%' => self.at += b[self.at..].iter().take_while(|c| !matches!(c, 10 | 13)).count(),
                _ => break,
            }
        }
        let c = b[self.at];
        self.at += 1;
        let two = b.get(self.at) == Some(&c);
        Some(match c {
            b'[' => Token::Open,
            b']' => Token::Close,
            b'<' if two => {
                self.at += 1;
                Token::DictOpen
            }
            b'>' if two => {
                self.at += 1;
                Token::DictClose
            }
            b'<' => {
                let n = b[self.at..].iter().take_while(|c| **c != b'>').count();
                let mut digits: Vec<u8> = b[self.at..self.at + n].iter().filter_map(|c| hex(*c)).collect();
                self.at = (self.at + n + 1).min(b.len());
                if digits.len() % 2 == 1 {
                    digits.push(0);
                }
                Token::Obj(Obj::Str(Rc::new(digits.chunks(2).map(|d| d[0] << 4 | d[1]).collect())))
            }
            b'(' => Token::Obj(Obj::Str(Rc::new(self.text()))),
            b'/' => {
                let n = b[self.at..].iter().take_while(|c| !ends(**c)).count();
                let raw = &b[self.at..self.at + n];
                self.at += n;
                let mut out = Vec::with_capacity(n);
                let mut i = 0;
                while i < raw.len() {
                    match (raw[i], raw.get(i + 1).and_then(|c| hex(*c)), raw.get(i + 2).and_then(|c| hex(*c))) {
                        (b'#', Some(h), Some(l)) => {
                            out.push(h << 4 | l);
                            i += 3;
                        }
                        (c, ..) => {
                            out.push(c);
                            i += 1;
                        }
                    }
                }
                Token::Obj(Obj::Name(Rc::new(out)))
            }
            c if ends(c) => Token::Word(vec![c]),
            _ => {
                let n = b[self.at..].iter().take_while(|c| !ends(**c)).count();
                let word = &b[self.at - 1..self.at + n];
                self.at += n;
                match number(word) {
                    Some(n) => Token::Obj(Obj::Num(n)),
                    None if word == b"null" => Token::Obj(Obj::Null),
                    // True and false say nothing that is needed here.
                    None if word == b"true" || word == b"false" => Token::Obj(Obj::Null),
                    None => Token::Word(word.to_vec()),
                }
            }
        })
    }

    fn text(&mut self) -> Vec<u8> {
        let (mut out, mut open) = (vec![], 1);
        while let Some(c) = self.b.get(self.at).copied() {
            self.at += 1;
            match c {
                b'(' => open += 1,
                b')' => {
                    open -= 1;
                    if open == 0 {
                        break;
                    }
                }
                b'\\' => {
                    let Some(c) = self.b.get(self.at).copied() else { break };
                    self.at += 1;
                    match c {
                        b'n' => out.push(10),
                        b'r' => out.push(13),
                        b't' => out.push(9),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'0'..=b'7' => {
                            let mut v = u32::from(c - b'0');
                            for _ in 0..2 {
                                let Some(d) = self.b.get(self.at).filter(|d| (b'0'..=b'7').contains(d)) else { break };
                                v = v * 8 + u32::from(d - b'0');
                                self.at += 1;
                            }
                            out.push(v as u8);
                        }
                        13 => self.at += usize::from(self.b.get(self.at) == Some(&10)),
                        10 => {}
                        c => out.push(c),
                    }
                    continue;
                }
                _ => {}
            }
            out.push(c);
        }
        out
    }
}

fn number(w: &[u8]) -> Option<f64> {
    if w.len() > 40 || !w.iter().all(|c| c.is_ascii_digit() || b"+-.".contains(c)) || !w.iter().any(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(w).ok()?.parse().ok().filter(|n: &f64| n.is_finite())
}

/// One value. `None` when there is none, or it is not whole.
fn value(l: &mut Lexer, first: Token, budget: &mut Budget, depth: usize) -> Res<Option<Obj>> {
    take(&mut budget.values, 1)?;
    if depth > DEPTH {
        return Ok(None);
    }
    Ok(match first {
        Token::Obj(o) => Some(o),
        Token::Open => list(l, budget, depth, false)?.map(|l| Obj::List(Rc::new(l))),
        Token::DictOpen => {
            let Some(all) = list(l, budget, depth, true)? else { return Ok(None) };
            let mut d = Dict::new();
            let mut all = all.into_iter();
            while let (Some(k), Some(v)) = (all.next(), all.next()) {
                if let Obj::Name(k) = k {
                    d.insert(k.to_vec(), v);
                }
            }
            Some(Obj::Dict(Rc::new(d)))
        }
        _ => None,
    })
}

fn list(l: &mut Lexer, budget: &mut Budget, depth: usize, dict: bool) -> Res<Option<Vec<Obj>>> {
    let mut out: Vec<Obj> = vec![];
    loop {
        match l.token(budget)? {
            None => return Ok(None),
            Some(Token::Close) if !dict => return Ok(Some(out)),
            Some(Token::DictClose) if dict => return Ok(Some(out)),
            // `12 0 R` stands for object 12.
            Some(Token::Word(w)) if w == b"R" => {
                if let [.., Obj::Num(n), Obj::Num(_)] = out[..] {
                    out.truncate(out.len() - 2);
                    out.push(Obj::Ref(n as u32));
                }
            }
            Some(Token::Word(w)) if w == b"endobj" || w == b"obj" => return Ok(None),
            Some(Token::Word(_)) => {}
            Some(t) => match value(l, t, budget, depth + 1)? {
                Some(v) => out.push(v),
                None => return Ok(None),
            },
        }
    }
}

fn find(b: &[u8], from: usize, what: &[u8]) -> Option<usize> {
    b.get(from..)?.windows(what.len()).position(|w| w == what).map(|i| from + i)
}

// ------------------------------------------------------------------ objects

struct Reader<'a> {
    b: &'a [u8],
    budget: Budget,
    objects: HashMap<u32, Obj>,
    root: Option<Obj>,
    encrypted: bool,
    /// Where each object was found.
    places: HashMap<u32, Place>,
    /// Another program may see other objects than these.
    doubtful: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    At(usize),
    /// In a pack of objects, by its number, and the its place there.
    In(u32, usize),
}

/// The number in front of `at`, and where it starts.
fn number_before(b: &[u8], mut at: usize) -> Option<(u32, usize)> {
    while at > 0 && blank(b[at - 1]) {
        at -= 1;
    }
    let digits = b[at.saturating_sub(11)..at].iter().rev().take_while(|c| c.is_ascii_digit()).count();
    let n = std::str::from_utf8(&b[at - digits..at]).ok()?.parse().ok()?;
    Some((n, at - digits))
}

/// Whether the object with this number begins at `at`.
fn begins(b: &[u8], at: usize, number: u32) -> bool {
    let words = b.get(at..).unwrap_or_default().iter().take(40).map(|c| if blank(*c) { ' ' } else { char::from(*c) }).collect::<String>();
    let mut words = words.split(' ').filter(|w| !w.is_empty());
    words.next().and_then(|n| n.parse().ok()) == Some(number) && words.next().is_some_and(|g| g.bytes().all(|c| c.is_ascii_digit())) && words.next().is_some_and(|w| w.starts_with("obj"))
}

impl Reader<'_> {
    fn load(&mut self) -> Res<()> {
        let b = self.b;
        let mut at = 0;
        let (mut packs, mut tables, mut twice) = (vec![], HashMap::new(), false);
        // By number: where it was, so that the later one counts.
        let mut from: HashMap<u32, usize> = HashMap::new();
        while at < b.len() {
            let trailer = b[at..].starts_with(b"trailer");
            let obj = b[at..].starts_with(b"obj") && at > 0 && !(b[at - 1] as char).is_ascii_alphabetic();
            take(&mut self.budget.work, 1)?;
            if !trailer && !obj {
                at += 1;
                continue;
            }
            let (id, start) = if obj { number_before(b, at).and_then(|(_, i)| number_before(b, i)) } else { None }.unzip();
            let start = start.unwrap_or(at);
            let mut l = Lexer { b, at: at + if obj { 3 } else { 7 } };
            at = l.at;
            if obj && id.is_none() {
                continue;
            }
            let Some(first) = l.token(&mut self.budget)? else { break };
            let Some(mut v) = value(&mut l, first, &mut self.budget, 0)? else { continue };
            at = l.at;
            if let Obj::Dict(d) = &v {
                let mut next = Lexer { b, at };
                if obj && matches!(next.token(&mut self.budget)?, Some(Token::Word(w)) if w == b"stream") {
                    let (start, end) = self.packed(d, next.at)?;
                    at = end;
                    v = Obj::Stream(d.clone(), start, end);
                }
            }
            let d = v.dict().cloned();
            let is = |k: &[u8]| d.as_ref().and_then(|d| d.get(&b"Type"[..])).and_then(Obj::name) == Some(k);
            if trailer || is(b"XRef") {
                let d = d.clone().unwrap_or_default();
                self.encrypted |= d.contains_key(&b"Encrypt"[..]);
                if let Some(r) = d.get(&b"Root"[..]) {
                    self.root = Some(r.clone());
                }
            }
            if is(b"ObjStm") {
                packs.push((at, id.unwrap_or(0), v.clone()));
            }
            if is(b"XRef") {
                tables.insert(start, v.clone());
            }
            if let Some(id) = id {
                twice |= from.insert(id, at).is_some();
                self.places.insert(id, Place::At(start));
                self.objects.insert(id, v);
            }
        }
        if self.encrypted {
            return Ok(());
        }
        for (place, number, pack) in packs {
            let Obj::Stream(d, ..) = &pack else { continue };
            let Some(data) = self.unpack(&pack)? else {
                self.doubtful = true;
                continue;
            };
            let n = |k: &[u8]| self.get(d, k).and_then(|o| o.num()).unwrap_or(0.0) as usize;
            let (count, first) = (n(b"N"), n(b"First"));
            let mut index = Lexer { b: &data, at: 0 };
            for i in 0..count.min(VALUES) {
                let (Some(Token::Obj(Obj::Num(id))), Some(Token::Obj(Obj::Num(at)))) = (index.token(&mut self.budget)?, index.token(&mut self.budget)?) else { break };
                let (id, at) = (id as u32, first.saturating_add(at as usize));
                if at >= data.len() || from.get(&id).is_some_and(|f| *f > place) {
                    continue;
                }
                let mut l = Lexer { b: &data, at };
                let Some(t) = l.token(&mut self.budget)? else { continue };
                if let Some(v) = value(&mut l, t, &mut self.budget, 0)? {
                    twice |= from.insert(id, place).is_some();
                    self.places.insert(id, Place::In(number, i));
                    self.objects.insert(id, v);
                }
            }
        }
        self.doubtful |= !self.as_listed(&tables)?.unwrap_or(!twice);
        Ok(())
    }

    /// Whether the objects are those that the tables of the file name. Most programs go by these, so a
    /// file could show one text here and another one there. `None` when it has no table.
    fn as_listed(&mut self, tables: &HashMap<usize, Obj>) -> Res<Option<bool>> {
        let b = self.b;
        let Some(at) = b.windows(9).rposition(|w| w == b"startxref") else { return Ok(None) };
        let mut l = Lexer { b, at: at + 9 };
        let Some(Token::Obj(Obj::Num(at))) = l.token(&mut self.budget)? else { return Ok(Some(false)) };
        let (mut todo, mut seen, mut known, mut root) = (vec![at as usize], HashSet::new(), HashSet::new(), None);
        // The newest table comes first, and what it says counts.
        while let Some(at) = todo.pop() {
            if !seen.insert(at) {
                continue;
            }
            let blanks = b.get(at..).map_or(0, |b| b.iter().take_while(|c| blank(**c)).count());
            take(&mut self.budget.work, blanks + 10)?;
            let at = at + blanks;
            let mut listed: Vec<(u32, Option<Place>)> = vec![];
            let d = if let Some(t @ Obj::Stream(d, ..)) = tables.get(&at) {
                let Some(data) = self.unpack(t)? else { return Ok(Some(false)) };
                let sizes: Vec<usize> = self.list(d, b"W")?.iter().filter_map(|o| o.num()).map(|n| n.clamp(0.0, 8.0) as usize).collect();
                let [a, x, y] = sizes[..] else { return Ok(Some(false)) };
                let of = self.list(d, b"Index")?;
                let mut of: Vec<usize> = of.iter().filter_map(|o| o.num()).map(|n| n.clamp(0.0, 1e9) as usize).collect();
                if of.is_empty() {
                    of = vec![0, usize::MAX];
                }
                let numbers = of.as_chunks::<2>().0.iter().flat_map(|[from, n]| (*from..).take(*n));
                take(&mut self.budget.work, data.len() * 2)?;
                for (n, r) in numbers.zip(data.chunks_exact((a + x + y).max(1))) {
                    take(&mut self.budget.values, 1)?;
                    let n_of = |r: &[u8]| r.iter().fold(0usize, |a, b| a << 8 | usize::from(*b));
                    let (kind, x, y) = (if a == 0 { 1 } else { n_of(&r[..a]) }, n_of(&r[a..a + x]), n_of(&r[a + x..]));
                    listed.push((n as u32, match kind { 1 => Some(Place::At(x)), 2 => Some(Place::In(x as u32, y)), _ => None }));
                }
                d.clone()
            } else if b.get(at..).is_some_and(|b| b.starts_with(b"xref")) {
                let mut l = Lexer { b, at: at + 4 };
                loop {
                    let from = match l.token(&mut self.budget)? {
                        Some(Token::Obj(Obj::Num(n))) => n as u32,
                        Some(Token::Word(w)) if w == b"trailer" => break,
                        _ => return Ok(Some(false)),
                    };
                    let Some(Token::Obj(Obj::Num(count))) = l.token(&mut self.budget)? else { return Ok(Some(false)) };
                    for n in 0..count as u32 {
                        take(&mut self.budget.work, 10)?;
                        take(&mut self.budget.values, 1)?;
                        let (Some(Token::Obj(Obj::Num(at))), Some(_), Some(Token::Word(w))) = (l.token(&mut self.budget)?, l.token(&mut self.budget)?, l.token(&mut self.budget)?) else { return Ok(Some(false)) };
                        listed.push((from.saturating_add(n), (w == b"n").then_some(Place::At(at as usize))));
                    }
                }
                let Some(t) = l.token(&mut self.budget)? else { return Ok(Some(false)) };
                match value(&mut l, t, &mut self.budget, 0)? {
                    Some(Obj::Dict(d)) => d,
                    _ => return Ok(Some(false)),
                }
            } else {
                return Ok(Some(false));
            };
            for (n, place) in listed {
                let place = place.map(|p| match p {
                    Place::At(at) => Place::At(at + b.get(at..).map_or(0, |b| b.iter().take_while(|c| blank(**c)).take(10).count())),
                    p => p,
                });
                // A place where this object is not, as many programs write for one they do not use, leads nobody
                // to another one: they look through the file, as this does.
                let leads = |p: &Place| match p {
                    Place::At(at) => begins(b, *at, n),
                    Place::In(..) => true,
                };
                if known.insert(n) && place.filter(leads).is_some_and(|p| self.places.get(&n) != Some(&p)) {
                    return Ok(Some(false));
                }
            }
            root = root.or_else(|| d.get(&b"Root"[..]).cloned());
            // Where both are, the one for newer programs counts first.
            for k in [&b"Prev"[..], &b"XRefStm"[..]] {
                todo.extend(d.get(k).and_then(Obj::num).map(|n| n as usize));
            }
        }
        // An object that no table names is not there for others. That it is read here does no harm.
        Ok(Some(matches!((&root, &self.root), (Some(Obj::Ref(a)), Some(Obj::Ref(b))) if a == b)))
    }

    /// Where the bytes of a stream are. What the file says of its length counts if its end is there.
    fn packed(&mut self, d: &Dict, mut at: usize) -> Res<(usize, usize)> {
        let b = self.b;
        at += usize::from(b.get(at) == Some(&13));
        at += usize::from(b.get(at) == Some(&10));
        let at = at.min(b.len());
        if let Some(n) = d.get(&b"Length"[..]).and_then(Obj::num).filter(|n| *n >= 0.0) {
            let end = at.saturating_add(n as usize);
            if self.ends(end) {
                return Ok((at, end));
            }
        }
        let end = find(b, at, b"endstream").unwrap_or(b.len());
        take(&mut self.budget.work, end - at)?;
        Ok((at, end))
    }

    /// Follow references, a few times.
    fn follow(&self, o: &Obj) -> Obj {
        let mut o = o;
        for _ in 0..8 {
            match o {
                Obj::Ref(n) => match self.objects.get(n) {
                    Some(next) => o = next,
                    None => return Obj::Null,
                },
                o => return o.clone(),
            }
        }
        Obj::Null
    }

    fn get(&self, d: &Dict, k: &[u8]) -> Option<Obj> {
        d.get(k).map(|o| self.follow(o)).filter(|o| !matches!(o, Obj::Null))
    }

    fn dict(&self, d: &Dict, k: &[u8]) -> Option<Rc<Dict>> {
        self.get(d, k)?.dict().cloned()
    }

    /// A list, or the one value that is there instead. Many places can have the same one, so going
    /// through it costs each time.
    fn list(&mut self, d: &Dict, k: &[u8]) -> Res<Rc<Vec<Obj>>> {
        let l = match self.get(d, k) {
            Some(Obj::List(l)) => l,
            o => Rc::new(o.into_iter().collect()),
        };
        take(&mut self.budget.work, l.len() * 8)?;
        Ok(l)
    }

    /// Where a stream ends for others, who go by the length that the file gives. That can be an object of
    /// its own, which was not read yet when the stream was. If it cannot be right, they may see something else.
    fn end(&mut self, d: &Dict, from: usize, to: usize) -> usize {
        if !d.contains_key(&b"Length"[..]) {
            return to;
        }
        let end = self.get(d, b"Length").and_then(|n| n.num()).filter(|n| *n >= 0.0).map(|n| from.saturating_add(n as usize));
        match end.filter(|e| self.ends(*e)) {
            Some(e) => e,
            None => {
                self.doubtful = true;
                to
            }
        }
    }

    /// Whether the end of a stream is written at `at`, perhaps after the end of a line.
    fn ends(&self, at: usize) -> bool {
        self.b.get(at..).is_some_and(|b| b.iter().take(4).position(|c| !blank(*c)).is_some_and(|i| b[i..].starts_with(b"endstream")))
    }

    /// The bytes of a stream, unpacked. `None` when it is packed in a way that text is not.
    fn unpack(&mut self, o: &Obj) -> Res<Option<Vec<u8>>> {
        let Obj::Stream(d, from, to) = o else { return Ok(None) };
        let to = self.end(d, *from, *to);
        let mut data = self.b[*from..to].to_vec();
        take(&mut self.budget.unpacked, data.len())?;
        let how = self.list(d, b"DecodeParms")?;
        let filters = self.list(d, b"Filter")?;
        if filters.len() > 4 {
            return Ok(None);
        }
        for (i, f) in filters.iter().enumerate() {
            let f = self.follow(f);
            let most = UNPACKED_ONE.min(self.budget.unpacked);
            let out = match f.name().unwrap_or_default() {
                b"FlateDecode" => inflate(&data, most),
                b"LZWDecode" => lzw(&data, most),
                b"ASCIIHexDecode" => {
                    let d: Vec<u8> = data.iter().take_while(|c| **c != b'>').filter_map(|c| hex(*c)).collect();
                    Some(d.chunks(2).map(|d| d[0] << 4 | d.get(1).unwrap_or(&0)).collect())
                }
                b"ASCII85Decode" => Some(ascii85(&data)),
                b"RunLengthDecode" => runs(&data, most),
                _ => return Ok(None),
            };
            data = out.ok_or(Stop::Budget)?;
            take(&mut self.budget.unpacked, data.len())?;
            if let Some(p) = how.get(i).map(|p| self.follow(p)).and_then(|p| p.dict().cloned()) {
                let n = |k: &[u8], or: usize| self.get(&p, k).and_then(|o| o.num()).map_or(or, |n| n.clamp(0.0, 100_000.0) as usize);
                if n(b"Predictor", 1) >= 10 {
                    data = predicted(&data, (n(b"Colors", 1) * n(b"BitsPerComponent", 8)).div_ceil(8), (n(b"Columns", 1) * n(b"Colors", 1) * n(b"BitsPerComponent", 8)).div_ceil(8));
                }
            }
        }
        Ok(Some(data))
    }

    /// The pages in their order, each with what it takes over from the parts above it.
    fn pages(&mut self) -> Res<Vec<Rc<Dict>>> {
        let mut out = vec![];
        let root = self.root.clone().and_then(|r| self.follow(&r).dict().cloned());
        let mut seen = HashSet::new();
        let mut todo: Vec<(Obj, Option<Obj>)> = root.and_then(|r| r.get(&b"Pages"[..]).cloned()).map(|p| (p, None)).into_iter().collect();
        while let Some((o, above)) = todo.pop() {
            take(&mut self.budget.work, 10)?;
            let Some(d) = self.follow(&o).dict().cloned() else { continue };
            let with = d.get(&b"Resources"[..]).cloned().or(above);
            match self.get(&d, b"Kids") {
                Some(Obj::List(kids)) => {
                    // A part that names itself. The same page twice is fine, and counts twice.
                    if matches!(o, Obj::Ref(n) if !seen.insert(n)) {
                        continue;
                    }
                    take(&mut self.budget.values, kids.len())?;
                    todo.extend(kids.iter().rev().map(|k| (k.clone(), with.clone())));
                }
                _ => {
                    take(&mut self.budget.values, d.len())?;
                    let mut page = (*d).clone();
                    if let Some(w) = with {
                        page.insert(b"Resources".to_vec(), w);
                    }
                    out.push(Rc::new(page));
                }
            }
        }
        if out.is_empty() {
            // The list of pages is lost, but they may be there.
            let page = |o: &Obj| o.dict().filter(|d| d.get(&b"Type"[..]).and_then(Obj::name) == Some(b"Page")).cloned();
            let mut all: Vec<_> = self.objects.iter().filter_map(|(n, o)| Some((*n, page(o)?))).collect();
            all.sort_by_key(|(n, _)| *n);
            out = all.into_iter().map(|(_, d)| d).collect();
        }
        Ok(out)
    }

    fn page(&mut self, page: &Rc<Dict>, w: &mut Writer) -> Res<()> {
        let with = self.dict(page, b"Resources").unwrap_or_default();
        let mut all = vec![];
        for c in self.list(page, b"Contents")?.iter() {
            let c = self.follow(c);
            match self.unpack(&c)? {
                Some(data) => {
                    take(&mut self.budget.unpacked, data.len())?;
                    all.extend(data);
                    all.push(b'\n');
                }
                None => w.missing |= matches!(c, Obj::Stream(..)),
            }
        }
        self.draw(&all, &with, w, UNIT, 0)?;
        // What was filled in to a form, and notes that are drawn on the page.
        for a in self.list(page, b"Annots")?.iter() {
            let Some(a) = self.follow(a).dict().cloned() else { continue };
            let Some(look) = self.dict(&a, b"AP").and_then(|ap| self.get(&ap, b"N")) else { continue };
            let look = match &look {
                Obj::Dict(states) => self.get(&a, b"AS").and_then(|s| self.get(states, s.name()?)),
                _ => Some(look),
            };
            w.last = None;
            self.form(look, &with, w, UNIT, 1)?;
        }
        Ok(())
    }

    fn form(&mut self, o: Option<Obj>, outer: &Rc<Dict>, w: &mut Writer, m: Matrix, depth: usize) -> Res<()> {
        let Some(o @ Obj::Stream(..)) = o else { return Ok(()) };
        let d = o.dict().cloned().unwrap_or_default();
        if self.get(&d, b"Subtype").and_then(|s| s.name().map(|n| n == b"Image")).unwrap_or(false) {
            w.pictures = true;
            return Ok(());
        }
        let data = if depth > FORMS { None } else { self.unpack(&o)? };
        let Some(data) = data else {
            w.missing = true;
            return Ok(());
        };
        let own = matrix(&self.list(&d, b"Matrix")?).unwrap_or(UNIT);
        let with = self.dict(&d, b"Resources").unwrap_or_else(|| outer.clone());
        self.draw(&data, &with, w, times(own, m), depth)
    }

    /// Go through what draws a page and write down its text.
    fn draw(&mut self, data: &[u8], with: &Rc<Dict>, w: &mut Writer, m: Matrix, depth: usize) -> Res<()> {
        let fonts = self.dict(with, b"Font").unwrap_or_default();
        let drawings = self.dict(with, b"XObject").unwrap_or_default();
        let mut l = Lexer { b: data, at: 0 };
        let mut args: Vec<Obj> = vec![];
        let mut s = State { m, font: None, size: 1.0, leading: 0.0, between: 0.0, words: 0.0, wide: 1.0 };
        let (mut line, mut at) = (UNIT, UNIT);
        let (mut kept, mut spare) = (vec![], ARGS);
        while let Some(t) = l.token(&mut self.budget)? {
            let op = match t {
                Token::Word(op) => op,
                t => {
                    args.extend(self.arg(&mut l, t, &mut spare)?);
                    if args.len() > 100 {
                        args.remove(0);
                    }
                    continue;
                }
            };
            let n = |i: usize| args.get(i).and_then(Obj::num).unwrap_or(0.0);
            match &op[..] {
                b"q" if kept.len() < 100 => kept.push(s.clone()),
                b"Q" => s = kept.pop().unwrap_or(s),
                b"cm" => s.m = matrix(&args).map_or(s.m, |x| times(x, s.m)),
                b"BT" => (line, at) = (UNIT, UNIT),
                b"Tf" => {
                    s.size = n(1);
                    s.font = match args.first().and_then(Obj::name).and_then(|f| fonts.get(f)) {
                        Some(f) => self.font(&f.clone(), w)?,
                        None => None,
                    };
                }
                b"TL" => s.leading = n(0),
                b"Tc" => s.between = n(0),
                b"Tw" => s.words = n(0),
                b"Tz" => s.wide = n(0) / 100.0,
                b"Td" | b"TD" => {
                    if op == b"TD" {
                        s.leading = -n(1);
                    }
                    line = times([1.0, 0.0, 0.0, 1.0, n(0), n(1)], line);
                    at = line;
                }
                b"Tm" => {
                    line = matrix(&args).unwrap_or(line);
                    at = line;
                }
                b"T*" | b"'" | b"\"" => {
                    line = times([1.0, 0.0, 0.0, 1.0, 0.0, -s.leading], line);
                    at = line;
                    if op != b"T*" {
                        if let Some(Obj::Str(t)) = args.last() {
                            at = w.show(&s, at, t)?;
                        }
                    }
                }
                b"Tj" => {
                    if let Some(Obj::Str(t)) = args.last() {
                        at = w.show(&s, at, t)?;
                    }
                }
                b"TJ" => {
                    if let Some(Obj::List(all)) = args.last() {
                        for o in all.iter() {
                            match o {
                                Obj::Str(t) => at = w.show(&s, at, t)?,
                                Obj::Num(n) => at = times([1.0, 0.0, 0.0, 1.0, -n / 1000.0 * s.size * s.wide, 0.0], at),
                                _ => {}
                            }
                        }
                    }
                }
                b"Do" => {
                    if let Some(x) = args.first().and_then(Obj::name).and_then(|x| self.get(&drawings, x)) {
                        self.form(Some(x), with, w, s.m, depth + 1)?;
                    }
                }
                // A small picture in the middle of it.
                b"ID" => loop {
                    w.pictures = true;
                    let Some(end) = find(data, l.at, b"EI") else {
                        l.at = data.len();
                        break;
                    };
                    take(&mut self.budget.work, end - l.at + 1)?;
                    l.at = end + 2;
                    if end > 0 && blank(data[end - 1]) && data.get(l.at).is_none_or(|c| blank(*c)) {
                        break;
                    }
                },
                _ => {}
            }
            args.clear();
            spare = ARGS;
        }
        Ok(())
    }

    /// A value for the next operator. It is not kept after that, so it has a budget of its own.
    fn arg(&mut self, l: &mut Lexer, first: Token, spare: &mut usize) -> Res<Option<Obj>> {
        let kept = std::mem::replace(&mut self.budget.values, *spare);
        let v = value(l, first, &mut self.budget, 0);
        *spare = std::mem::replace(&mut self.budget.values, kept);
        v
    }

    fn font(&mut self, at: &Obj, w: &mut Writer) -> Res<Option<Rc<Font>>> {
        if let Obj::Ref(n) = at {
            if let Some(f) = w.fonts.get(n) {
                return Ok(Some(f.clone()));
            }
        }
        let Some(d) = self.follow(at).dict().cloned() else { return Ok(None) };
        // A font without a number is read again each time.
        take(&mut self.budget.work, 5000)?;
        let mut f = Font { wide: false, utf16: false, map: HashMap::new(), widths: HashMap::new(), width: 500.0 };
        let below = self.list(&d, b"DescendantFonts")?.first().map(|o| self.follow(o)).and_then(|o| o.dict().cloned());
        let encoding = self.get(&d, b"Encoding");
        f.wide = below.is_some();
        if let Some(below) = below {
            let name = encoding.as_ref().and_then(Obj::name).unwrap_or_default();
            f.utf16 = name.windows(4).any(|w| w == b"UCS2") || name.windows(5).any(|w| w == b"UTF16");
            f.width = self.get(&below, b"DW").and_then(|o| o.num()).unwrap_or(1000.0);
            // `c [w w w]` or `from to w`.
            let all = self.list(&below, b"W")?;
            let mut i = 0;
            while let (Some(a), Some(b)) = (all.get(i).and_then(Obj::num), all.get(i + 1)) {
                match self.follow(b) {
                    Obj::List(ws) => {
                        take(&mut self.budget.values, ws.len())?;
                        for (k, x) in ws.iter().enumerate() {
                            f.widths.insert((a as u32).saturating_add(k as u32), x.num().unwrap_or(f.width));
                        }
                        i += 2;
                    }
                    Obj::Num(b) => {
                        let x = all.get(i + 2).and_then(Obj::num).unwrap_or(f.width);
                        let to = (b as u32).min((a as u32).saturating_add(CHARS as u32));
                        take(&mut self.budget.values, to.saturating_sub(a as u32) as usize + 1)?;
                        (a as u32..=to).for_each(|c| _ = f.widths.insert(c, x));
                        i += 3;
                    }
                    _ => break,
                }
            }
        } else {
            let first = self.get(&d, b"FirstChar").and_then(|o| o.num()).unwrap_or(0.0) as u32;
            for (i, x) in self.list(&d, b"Widths")?.iter().take(256).enumerate() {
                f.widths.insert(first.saturating_add(i as u32), self.follow(x).num().unwrap_or(500.0));
            }
            let (base, changes) = match &encoding {
                Some(Obj::Name(n)) => (n.to_vec(), Rc::default()),
                Some(o) => {
                    let e = o.dict().cloned().unwrap_or_default();
                    (self.get(&e, b"BaseEncoding").and_then(|b| b.name().map(<[u8]>::to_vec)).unwrap_or_default(), self.list(&e, b"Differences")?)
                }
                None => (vec![], Rc::default()),
            };
            for c in 0..=255u8 {
                if let Some(x) = if base == b"MacRomanEncoding" { mac(c) } else { windows(c) } {
                    f.map.insert(c.into(), x.to_string());
                }
            }
            let mut c = 0u32;
            // A font has 256 codes. One without a number is read again each time.
            w.missing |= changes.len() > 1000;
            for o in changes.iter().take(1000) {
                match o {
                    Obj::Num(n) => c = *n as u32,
                    Obj::Name(n) => {
                        match named(n) {
                            Some(x) => f.map.insert(c, x.to_string()),
                            None => f.map.remove(&c),
                        };
                        c = c.saturating_add(1);
                    }
                    _ => {}
                }
            }
        }
        if let Some(o @ Obj::Stream(..)) = self.get(&d, b"ToUnicode") {
            match self.unpack(&o)? {
                Some(data) => self.names(&data, &mut f)?,
                None => w.missing = true,
            }
        } else if encoding.is_none() && self.dict(&d, b"FontDescriptor").is_some_and(|d| self.get(&d, b"Flags").and_then(|f| f.num()).unwrap_or(0.0) as u32 & 32 == 0 && [&b"FontFile"[..], b"FontFile2", b"FontFile3"].iter().any(|k| d.contains_key(*k))) {
            // Only the font in the file knows what its codes look like. One with ordinary letters says so.
            w.missing = true;
        }
        let f = Rc::new(f);
        if let Obj::Ref(n) = at {
            w.fonts.insert(*n, f.clone());
        }
        Ok(Some(f))
    }

    /// The table that says which character a code stands for.
    fn names(&mut self, data: &[u8], f: &mut Font) -> Res<()> {
        let mut l = Lexer { b: data, at: 0 };
        let (mut args, mut spare): (Vec<Obj>, usize) = (vec![], ARGS);
        let code = |o: &Obj| if let Obj::Str(s) = o { Some(s.iter().take(4).fold(0u32, |a, b| a << 8 | u32::from(*b))) } else { None };
        while let Some(t) = l.token(&mut self.budget)? {
            let op = match t {
                Token::Word(op) => op,
                t => {
                    args.extend(self.arg(&mut l, t, &mut spare)?);
                    continue;
                }
            };
            match &op[..] {
                b"endbfchar" => {
                    for p in args.as_chunks::<2>().0 {
                        if let (Some(c), Obj::Str(to)) = (code(&p[0]), &p[1]) {
                            f.name(c, utf16(to), &mut self.budget)?;
                        }
                    }
                }
                b"endbfrange" => {
                    for p in args.as_chunks::<3>().0 {
                        let (Some(a), Some(b)) = (code(&p[0]), code(&p[1])) else { continue };
                        match &p[2] {
                            Obj::List(all) => {
                                for (o, c) in all.iter().zip(a..=b) {
                                    if let Obj::Str(to) = o {
                                        f.name(c, utf16(to), &mut self.budget)?;
                                    }
                                }
                            }
                            Obj::Str(to) => {
                                let mut to = to[..to.len().min(32)].to_vec();
                                for c in (a..=b).take(CHARS) {
                                    f.name(c, utf16(&to), &mut self.budget)?;
                                    // The last two bytes count up.
                                    for x in to.iter_mut().rev().take(2) {
                                        *x = x.wrapping_add(1);
                                        if *x != 0 {
                                            break;
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            args.clear();
            spare = ARGS;
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ text

type Matrix = [f64; 6];
const UNIT: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `a`, and then `b`.
fn times(a: Matrix, b: Matrix) -> Matrix {
    [a[0] * b[0] + a[1] * b[2], a[0] * b[1] + a[1] * b[3], a[2] * b[0] + a[3] * b[2], a[2] * b[1] + a[3] * b[3], a[4] * b[0] + a[5] * b[2] + b[4], a[4] * b[1] + a[5] * b[3] + b[5]]
}

fn matrix(args: &[Obj]) -> Option<Matrix> {
    let all: Vec<f64> = args.iter().filter_map(Obj::num).collect();
    all.try_into().ok()
}

struct Font {
    /// Two bytes for a character.
    wide: bool,
    /// The codes are characters already.
    utf16: bool,
    map: HashMap<u32, String>,
    widths: HashMap<u32, f64>,
    width: f64,
}

impl Font {
    fn name(&mut self, c: u32, to: String, budget: &mut Budget) -> Res<()> {
        take(&mut budget.values, 1)?;
        self.map.insert(c, to);
        Ok(())
    }
}

#[derive(Clone)]
struct State {
    m: Matrix,
    font: Option<Rc<Font>>,
    size: f64,
    leading: f64,
    between: f64,
    words: f64,
    wide: f64,
}

struct Writer {
    out: String,
    fonts: HashMap<u32, Rc<Font>>,
    /// Where the last text ended, and how high it was.
    last: Option<(f64, f64, f64)>,
    /// Characters that were read, and those that nothing names. A few of these are bullets and the like.
    known: usize,
    unknown: usize,
    /// How many of the last ones nothing names, and whether that was ever a whole word: it could be a key.
    in_a_row: usize,
    unnamed: bool,
    /// A part of a page is packed in an unknown way.
    missing: bool,
    /// Something is drawn that may show words, and is no text.
    pictures: bool,
}

impl Writer {
    /// Write a piece of text down, and return where the next one goes.
    fn show(&mut self, s: &State, at: Matrix, codes: &[u8]) -> Res<Matrix> {
        let place = times(at, s.m);
        let high = (s.size * (place[2].powi(2) + place[3].powi(2)).sqrt()).abs().max(0.1);
        let mut piece = String::new();
        let mut moved = 0.0;
        let step = if s.font.as_ref().is_some_and(|f| f.wide) { 2 } else { 1 };
        for c in codes.chunks(step) {
            let code = c.iter().fold(0u32, |a, b| a << 8 | u32::from(*b));
            let name = match &s.font {
                Some(f) if f.utf16 => char::from_u32(code).map(String::from),
                Some(f) => f.map.get(&code).cloned(),
                None => windows(c[0]).map(String::from),
            };
            self.in_a_row = if name.is_some() { 0 } else { self.in_a_row + 1 };
            self.unnamed |= self.in_a_row >= 4;
            match name {
                Some(n) => n.chars().for_each(|c| match c {
                    // Two letters drawn as one. A search for a word or a key would miss it.
                    'ﬀ' => piece.push_str("ff"),
                    'ﬁ' => piece.push_str("fi"),
                    'ﬂ' => piece.push_str("fl"),
                    'ﬃ' => piece.push_str("ffi"),
                    'ﬄ' => piece.push_str("ffl"),
                    c if c.is_control() || c == '\u{a0}' => piece.push(' '),
                    c => piece.push(c),
                }),
                None => self.unknown += 1,
            }
            // Looked at here, since one code can stand for many characters.
            if self.out.len() + piece.len() >= MAX_TEXT {
                return Err(Stop::Full);
            }
            let width = s.font.as_ref().map_or(500.0, |f| f.widths.get(&code).copied().unwrap_or(f.width));
            moved += (width / 1000.0 * s.size + s.between + if step == 1 && code == 32 { s.words } else { 0.0 }) * s.wide;
        }
        self.known += piece.chars().count();
        let next = times([1.0, 0.0, 0.0, 1.0, moved, 0.0], at);
        if piece.is_empty() {
            return Ok(next);
        }
        if let Some((x, y, h)) = self.last {
            let (dx, dy) = (place[4] - x, (place[5] - y).abs());
            if dy > 0.5 * h.max(high) {
                self.out.push('\n');
            } else if (dx > 0.15 * high || dx < -high) && !self.out.ends_with([' ', '\n']) && !piece.starts_with(' ') {
                self.out.push(' ');
            }
        }
        self.out.push_str(&piece);
        let end = times(next, s.m);
        self.last = Some((end[4], end[5], high));
        Ok(next)
    }
}

fn utf16(b: &[u8]) -> String {
    if let [c] = b {
        return char::from(*c).to_string();
    }
    let all: Vec<u16> = b.as_chunks::<2>().0.iter().take(16).map(|c| u16::from_be_bytes(*c)).collect();
    String::from_utf16_lossy(&all)
}

fn windows(c: u8) -> Option<char> {
    const HIGH: &str = "€\0‚ƒ„…†‡ˆ‰Š‹Œ\0Ž\0\0‘’“”•–—˜™š›œ\0žŸ";
    match c {
        0x20..=0x7e | 0xa0..=0xff => Some(c.into()),
        0x80..=0x9f => HIGH.chars().nth(usize::from(c - 0x80)).filter(|c| *c != '\0'),
        9 | 10 | 13 => Some(' '),
        _ => None,
    }
}

fn mac(c: u8) -> Option<char> {
    const HIGH: &str = "ÄÅÇÉÑÖÜáàâäãåçéèêëíìîïñóòôöõúùûü†°¢£§•¶ß®©™´¨≠ÆØ∞±≤≥¥µ∂∑∏π∫ªºΩæø¿¡¬√ƒ≈∆«»… ÀÃÕŒœ–—“”‘’÷◊ÿŸ⁄€‹›ﬁﬂ‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\u{f8ff}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇ";
    if c < 0x80 { windows(c) } else { HIGH.chars().nth(usize::from(c - 0x80)) }
}

/// The character behind the name of a glyph.
fn named(n: &[u8]) -> Option<char> {
    let n = std::str::from_utf8(n).ok()?;
    let n = n.split('.').next().filter(|x| !x.is_empty())?;
    let mut chars = n.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Some(c);
    }
    if let Some(h) = n.strip_prefix("uni").or_else(|| n.strip_prefix('u')).filter(|h| (4..=6).contains(&h.len())) {
        if let Some(c) = u32::from_str_radix(h, 16).ok().and_then(char::from_u32) {
            return Some(c);
        }
    }
    const NAMES: &str = "space  exclam ! quotedbl \" numbersign # dollar $ percent % ampersand & quotesingle ' parenleft ( parenright ) asterisk * plus + comma , \
        hyphen - minus − period . slash / zero 0 one 1 two 2 three 3 four 4 five 5 six 6 seven 7 eight 8 nine 9 colon : semicolon ; less < equal = greater > question ? at @ \
        bracketleft [ backslash \\ bracketright ] asciicircum ^ underscore _ grave ` braceleft { bar | braceright } asciitilde ~ \
        quoteleft ‘ quoteright ’ quotedblleft “ quotedblright ” quotesinglbase ‚ quotedblbase „ guillemotleft « guillemotright » guilsinglleft ‹ guilsinglright › \
        endash – emdash — bullet • ellipsis … dagger † daggerdbl ‡ section § paragraph ¶ degree ° periodcentered · trademark ™ registered ® copyright © \
        Euro € sterling £ yen ¥ cent ¢ currency ¤ fi ﬁ fl ﬂ ff ﬀ ffi ﬃ ffl ﬄ germandbls ß ae æ AE Æ oe œ OE Œ oslash ø Oslash Ø aring å Aring Å dotlessi ı \
        multiply × divide ÷ plusminus ± notequal ≠ lessequal ≤ greaterequal ≥ infinity ∞ mu µ onehalf ½ onequarter ¼ threequarters ¾ exclamdown ¡ questiondown ¿";
    static KNOWN: std::sync::LazyLock<HashMap<&str, char>> = std::sync::LazyLock::new(|| {
        let all: Vec<&str> = NAMES.split_ascii_whitespace().skip(1).collect();
        all.as_chunks::<2>().0.iter().filter_map(|[k, v]| Some((*k, v.chars().next()?))).collect()
    });
    if n == "space" || n == "nbspace" {
        return Some(' ');
    }
    if let Some(c) = KNOWN.get(n) {
        return Some(*c);
    }
    // `eacute`: a letter and what is on it.
    let letter = n.chars().next()?;
    let row = match &n[letter.len_utf8()..] {
        "acute" => "aáeéiíoóuúyýAÁEÉIÍOÓUÚYÝcćnńsśzźCĆNŃSŚZŹ",
        "grave" => "aàeèiìoòuùAÀEÈIÌOÒUÙ",
        "circumflex" => "aâeêiîoôuûAÂEÊIÎOÔUÛ",
        "dieresis" => "aäeëiïoöuüyÿAÄEËIÏOÖUÜYŸ",
        "tilde" => "aãnñoõAÃNÑOÕ",
        "caron" => "cčsšzžrřeěnňCČSŠZŽRŘEĚNŇ",
        "cedilla" => "cçsşCÇSŞ",
        "ogonek" => "aąeęAĄEĘ",
        "slash" => "lłLŁ",
        _ => return None,
    };
    let row: Vec<char> = row.chars().collect();
    row.chunks(2).find(|p| p[0] == letter).map(|p| p[1])
}

// ------------------------------------------------------------------ unpacking

/// `None` when more than `most` comes out. A damaged end gives what is there before it.
fn inflate(b: &[u8], most: usize) -> Option<Vec<u8>> {
    use miniz_oxide::inflate::{decompress_to_vec_with_limit, decompress_to_vec_zlib_with_limit, TINFLStatus};
    match decompress_to_vec_zlib_with_limit(b, most) {
        Ok(v) => Some(v),
        Err(e) if e.status == TINFLStatus::HasMoreOutput => None,
        Err(e) if !e.output.is_empty() => Some(e.output),
        // Some leave the two bytes in front out, or have them wrong.
        Err(_) => match decompress_to_vec_with_limit(b.get(2..).unwrap_or_default(), most) {
            Ok(v) => Some(v),
            Err(e) if e.status == TINFLStatus::HasMoreOutput => None,
            Err(e) => Some(e.output),
        },
    }
}

fn runs(b: &[u8], most: usize) -> Option<Vec<u8>> {
    let (mut out, mut at) = (vec![], 0);
    while let Some(n) = b.get(at).copied().filter(|n| *n != 128) {
        if n < 128 {
            let end = (at + 2 + usize::from(n)).min(b.len());
            out.extend(&b[at + 1..end]);
            at = end;
        } else {
            let Some(c) = b.get(at + 1) else { break };
            out.extend(std::iter::repeat_n(*c, 257 - usize::from(n)));
            at += 2;
        }
        if out.len() > most {
            return None;
        }
    }
    Some(out)
}

fn ascii85(b: &[u8]) -> Vec<u8> {
    let (mut out, mut group) = (vec![], vec![]);
    let mut put = |g: &[u32]| {
        let n = g.len();
        let v = g.iter().copied().chain(std::iter::repeat(84)).take(5).fold(0u32, |a, d| a.wrapping_mul(85).wrapping_add(d));
        out.extend(&v.to_be_bytes()[..n - 1]);
    };
    for c in b.iter().filter(|c| !blank(**c)) {
        match c {
            b'z' if group.is_empty() => put(&[0; 5]),
            b'!'..=b'u' => {
                group.push(u32::from(c - b'!'));
                if group.len() == 5 {
                    put(&std::mem::take(&mut group));
                }
            }
            _ => break,
        }
    }
    if group.len() > 1 {
        put(&group);
    }
    out
}

fn lzw(b: &[u8], most: usize) -> Option<Vec<u8>> {
    // Each entry: the one before it, and one more byte.
    let mut table: Vec<(u16, u8)> = vec![];
    let (mut out, mut bits, mut have, mut size, mut last) = (vec![], 0u32, 0, 9, None::<u16>);
    let mut word = vec![];
    for x in b {
        bits = bits << 8 | u32::from(*x);
        have += 8;
        if have < size {
            continue;
        }
        have -= size;
        let code = (bits >> have & ((1 << size) - 1)) as u16;
        bits &= (1 << have) - 1;
        if code == 256 {
            table.clear();
            (size, last) = (9, None);
            continue;
        }
        if code == 257 {
            break;
        }
        let known = usize::from(code) < 258 + table.len();
        word.clear();
        let mut at = if known { code } else { last? };
        while at >= 258 {
            let (before, c) = table[usize::from(at) - 258];
            word.push(c);
            at = before;
        }
        word.push(at as u8);
        let first = at as u8;
        word.reverse();
        if !known {
            word.push(first);
        }
        if out.len() + word.len() > most {
            return None;
        }
        out.extend(&word);
        if let Some(l) = last.filter(|_| table.len() < 4096 - 258) {
            table.push((l, first));
        }
        last = Some(code.min(257 + table.len() as u16));
        size = match table.len() + 258 + 1 {
            n if n >= 2048 => 12,
            n if n >= 1024 => 11,
            n if n >= 512 => 10,
            _ => 9,
        };
    }
    Some(out)
}

/// Undo what PNG does to a row before it is packed.
fn predicted(b: &[u8], one: usize, row: usize) -> Vec<u8> {
    // A row is never longer than all there is, whatever the file says.
    let (one, row) = (one.max(1), row.clamp(1, b.len().max(1)));
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut above = vec![0u8; row];
    for r in b.chunks(row + 1) {
        let mut now = vec![0u8; row];
        for i in 0..r.len() - 1 {
            let (left, up) = (if i >= one { now[i - one] } else { 0 }, above[i]);
            let corner = if i >= one { above[i - one] } else { 0 };
            let add = match r[0] {
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                4 => {
                    let p = i32::from(left) + i32::from(up) - i32::from(corner);
                    let d = |x: u8| (p - i32::from(x)).abs();
                    if d(left) <= d(up) && d(left) <= d(corner) { left } else if d(up) <= d(corner) { up } else { corner }
                }
                _ => 0,
            };
            now[i] = r[i + 1].wrapping_add(add);
        }
        out.extend(&now[..r.len() - 1]);
        above = now;
    }
    out
}

#[cfg(test)]
mod tests;
