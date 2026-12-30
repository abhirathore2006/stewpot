use super::*;

/// A PDF of these objects, numbered from 1. The first is its root.
fn pdf(objects: &[&str]) -> Vec<u8> {
    let mut out = "%PDF-1.7\n".to_string();
    for (i, o) in objects.iter().enumerate() {
        out += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
    }
    out += "trailer\n<< /Root 1 0 R >>\n%%EOF";
    out.into_bytes()
}

fn stream(more: &str, text: &str) -> String {
    format!("<< /Length {} {more} >>\nstream\n{text}\nendstream", text.len())
}

const ROOT: &str = "<< /Type /Catalog /Pages 2 0 R >>";
const ONE: &str = "<< /Type /Pages /Kids [3 0 R] /Count 1 /Resources << /Font << /F1 5 0 R >> /XObject << /X 6 0 R >> >> >>";
const PAGE: &str = "<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>";
const PLAIN: &str = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";

fn drawn(text: &str, font: &str, more: &[&str]) -> Pdf {
    let s = stream("", text);
    let mut all = vec![ROOT, ONE, PAGE, &s, font];
    all.extend(more);
    read(&pdf(&all)).unwrap()
}

fn zipped(b: &[u8]) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec_zlib(b, 6)
}

/// With a packed stream, whose bytes are no text.
fn packed(more: &str, bytes: &[u8]) -> Vec<u8> {
    [format!("<< /Length {} {more} >>\nstream\n", bytes.len()).as_bytes(), bytes, b"\nendstream"].concat()
}

#[test]
fn words_and_lines() {
    let p = drawn("BT /F1 12 Tf 72 720 Td (Hello \\(big\\) w\\366rld) Tj 0 -14 Td [(Sec) 20 (ond) -400 (line)] TJ T* <41 42> Tj ET", PLAIN, &[]);
    assert_eq!((p.text.as_str(), p.pages, p.complete), ("Hello (big) wörld\nSecond line AB", 1, true));
}

#[test]
fn a_font_with_its_own_characters() {
    let map = stream("", "2 beginbfchar <0001> <0048> <0002> <00660069> endbfchar 1 beginbfrange <0010> <0012> <0061> endbfrange 1 beginbfrange <0020> <0021> [<0394> <D83DDE00>] endbfrange");
    let font = "<< /Type /Font /Subtype /Type0 /Encoding /Identity-H /DescendantFonts [<< /DW 600 /W [1 [500 500] 16 18 550] >>] /ToUnicode 7 0 R >>";
    let p = drawn("BT /F1 10 Tf <00010002001000110012 00200021> Tj ET", font, &["null", &map]);
    assert_eq!((p.text.as_str(), p.complete), ("HfiabcΔ😀", true));
    // Without the table nobody can tell what the codes are, and that is said.
    let p = drawn("BT /F1 10 Tf <00010002> Tj ET", &font.replace("/ToUnicode 7 0 R", ""), &[]);
    assert_eq!((p.text.as_str(), p.complete), ("", false));
}

#[test]
fn names_of_glyphs_and_other_tables() {
    let font = "<< /Type /Font /Subtype /Type1 /Encoding << /BaseEncoding /MacRomanEncoding /Differences [1 /eacute /uni20AC /fi /germandbls /zcaron] >> >>";
    assert_eq!(drawn("BT /F1 9 Tf (\\001\\002\\003\\004\\005\\212) Tj ET", font, &[]).text, "é€fißžä");
    let odd = "<< /Type /Font /Subtype /Type1 /Encoding << /Differences [1 /éa /é#C3#A9 /éacute] >> >>";
    drawn("BT /F1 9 Tf (\\001\\002\\003) Tj ET", odd, &[]);
    assert_eq!((0x80..=0xffu8).filter(|c| mac(*c).is_some()).count(), 128);
}

#[test]
fn drawings_forms_and_notes_count() {
    let x = stream("/Subtype /Form", "BT /F1 9 Tf (in a drawing) Tj ET");
    let filled = stream("/Subtype /Form", "BT (filled in) Tj ET");
    let page = "<< /Type /Page /Contents 4 0 R /Annots [<< /Subtype /Widget /AP << /N 7 0 R >> >>] >>";
    let s = stream("", "BT (page) Tj ET /X Do BI /W 1 ID (no text) Tj EI BT 0 -50 Td (after) Tj ET");
    let p = read(&pdf(&[ROOT, ONE, page, &s, PLAIN, &x, &filled])).unwrap();
    for t in ["page", "in a drawing", "after", "filled in"] {
        assert!(p.text.contains(t), "{t}: {}", p.text);
    }
    assert!(!p.text.contains("no text"), "{}", p.text);
}

#[test]
fn packed_objects_and_pages() {
    let content = zipped(b"BT (packed) Tj ET");
    // Pages in a pack, as most programs write them now, with rows changed as in a PNG.
    let inner = "3 0 4 60 << /Type /Page /Contents 9 0 R >>";
    let inner = format!("{inner}{}<< /Type /Page /Contents [10 0 R] >>", " ".repeat(8 + 60 - inner.len()));
    let mut b = b"%PDF-1.7\n1 0 obj << /Pages 2 0 R >> endobj 2 0 obj << /Kids [3 0 R 4 0 R 2 0 R] >> endobj\n5 0 obj ".to_vec();
    b.extend(packed("/Type /ObjStm /N 2 /First 8 /Filter /FlateDecode", &zipped(inner.as_bytes())));
    b.extend(b" endobj 9 0 obj ");
    b.extend(packed("/Filter [/FlateDecode]", &content));
    b.extend(b" endobj 10 0 obj ");
    b.extend(packed("/Filter /ASCII85Decode", b"6<#'\\7PQ#@1a#b0+>GQ(+?(u.+B2ko-qIocCi:FtDfTZ).9(%)78s~>"));
    b.extend(b" endobj 11 0 obj ");
    b.extend(packed("/Type /XRef /Root 1 0 R", b"\0\0"));
    let p = read(&b).unwrap();
    assert_eq!(p.pages, 2, "a list that holds itself ends: {p:?}");
    assert!(p.text.starts_with("packed\n\n[Page 2]"), "{p:?}");
}

#[test]
fn ways_to_pack() {
    assert_eq!(ascii85(b"87cURD]i,\"Ebo80~>"), b"Hello World!");
    assert_eq!(runs(&[2, b'a', b'b', b'c', 254, b'x', 128, 9], 100).unwrap(), b"abcxxx");
    assert_eq!(lzw(&[0x80, 0x0b, 0x60, 0x50, 0x22, 0x0c, 0x0c, 0x85, 0x01], 100).unwrap(), [45, 45, 45, 45, 45, 65, 45, 45, 45, 66]);
    assert_eq!(predicted(&[2, 1, 2, 2, 1, 1, 1, 5, 5], 1, 2), [1, 2, 2, 3, 5, 10]);
    // A row as long as the file claims would take all memory and end the process.
    assert_eq!(predicted(&[0, 7], 1 << 40, 1 << 46), [7]);
}

#[test]
fn the_later_version_counts() {
    let mut b = pdf(&[ROOT, ONE, PAGE, &stream("", "BT (old) Tj ET"), PLAIN]);
    b.extend(format!("\n4 0 obj {} endobj", stream("", "BT (new) Tj ET")).as_bytes());
    assert_eq!(read(&b).unwrap().text, "new");
}

#[test]
fn a_scan_has_no_text_and_a_locked_file_is_refused() {
    let p = drawn("q 600 0 0 800 0 0 cm /X Do Q", PLAIN, &[&stream("/Subtype /Image /Filter /DCTDecode", "BT (x) Tj ET")]);
    assert_eq!((p.text.as_str(), p.pages), ("", 1));
    let b = String::from_utf8(pdf(&[ROOT, ONE, PAGE])).unwrap().replace("/Root 1 0 R", "/Root 1 0 R /Encrypt 9 0 R");
    assert!(read(b.as_bytes()).unwrap_err().contains("encrypted"));
    assert!(read(b"%PDF-1.7 nothing").unwrap_err().contains("damaged"));
}

#[test]
fn many_pages_are_refused() {
    let kids = |n: usize| format!("<< /Kids [{}] >>", "<< /Type /Page >> ".repeat(n));
    assert_eq!(read(&pdf(&[ROOT, &kids(MAX_PAGES)])).unwrap().pages, MAX_PAGES);
    assert!(read(&pdf(&[ROOT, &kids(MAX_PAGES + 1)])).unwrap_err().contains("101 pages"));
}

/// Files that are made to take for ever, or all memory. Each ends soon.
#[test]
fn bombs_end() {
    let start = std::time::Instant::now();
    let bomb = zipped(&vec![b' '; 100 << 20]);
    let mut b = pdf(&[ROOT, ONE, PAGE]);
    b.extend(b"\n4 0 obj ");
    b.extend(packed("/Filter /FlateDecode", &bomb));
    assert!(read(&b).unwrap_err().contains("too much work"), "unpacked bytes");
    // A drawing that draws itself, many times.
    let x = stream("/Subtype /Form /Resources << /XObject << /X 6 0 R >> >>", &"/X Do ".repeat(2000));
    let r = read(&pdf(&[ROOT, ONE, PAGE, &stream("", "/X Do"), PLAIN, &x]));
    assert!(r.unwrap_err().contains("too much work"), "drawings");
    let nested = format!("1 0 obj {}", "[".repeat(1 << 20));
    assert!(read(format!("%PDF-1.7 {nested}").as_bytes()).is_err());
    assert!(read(format!("%PDF-1.7 {}", "1 0 obj (".repeat(1 << 18)).as_bytes()).is_err(), "texts without an end");
    assert!(read(format!("%PDF-1.7 1 0 obj [{}", "1 ".repeat(4 << 20)).as_bytes()).is_err(), "values");
    let map = stream("", &"1 beginbfrange <0000> <FFFFFFFF> <0041> endbfrange ".repeat(1000));
    let font = "<< /Subtype /Type0 /DescendantFonts [<< >>] /ToUnicode 7 0 R >>";
    assert!(read(&pdf(&[ROOT, ONE, PAGE, &stream("", "/F1 9 Tf"), font, "null", &map])).is_err(), "characters");
    // Much text is cut, and that is said.
    let long = drawn(&format!("BT {} ET", "(0123456789) Tj ".repeat(MAX_TEXT / 10 + 5)), PLAIN, &[]);
    assert!(!long.complete && long.text.len() <= MAX_TEXT && long.text.len() > MAX_TEXT / 2);
    assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
}

/// Whatever is changed in a file, reading it ends without a panic.
#[test]
fn damaged_files_do_no_harm() {
    let whole = pdf(&[ROOT, ONE, PAGE, &stream("", "BT /F1 12 Tf 1 0 0 1 72 720 Tm (Hello) Tj /X Do ET"), PLAIN, &stream("/Subtype /Form", "BT (x) Tj ET")]);
    let mut seed = 7u32;
    for _ in 0..20_000 {
        let mut b = whole.clone();
        for _ in 0..4 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let at = (seed >> 8) as usize % b.len();
            b[at] = (seed >> 3) as u8;
        }
        let _ = read(&b[..b.len() - (seed >> 16) as usize % 40]);
    }
}

#[test]
fn a_page_that_is_named_again_counts_again() {
    let of = |n: usize| {
        let all = format!("<< /Type /Pages /Kids [{} 2 0 R] /Count 1 /Resources << /Font << /F1 5 0 R >> >> >>", "3 0 R ".repeat(n));
        read(&pdf(&[ROOT, &all, PAGE, &stream("", "BT /F1 9 Tf (hi) Tj ET"), PLAIN]))
    };
    assert_eq!(of(3).map(|p| p.pages), Ok(3));
    assert!(of(MAX_PAGES + 1).unwrap_err().contains("101 pages"));
}

/// What masking could not look at is said, or a key could go out without a word.
#[test]
fn a_part_that_cannot_be_read_is_said() {
    let long = "a".repeat(2000);
    let font = "<< /Type /Font /Subtype /Type1 /Encoding << /Differences [1 /g1 /g2 /g3 /g4 /g5] >> >>";
    let p = |odd: &str| drawn(&format!("BT /F1 9 Tf ({long}) Tj ({odd}) Tj ET"), font, &[]);
    assert!(p("\\001 \\002").complete, "a few signs are bullets and the like");
    assert!(!p("\\001\\002\\003\\004\\005").complete, "a word");
    for how in ["/Filter /Crypt", "/Filter [/ASCIIHexDecode /ASCIIHexDecode /ASCIIHexDecode /ASCIIHexDecode /ASCIIHexDecode]"] {
        let page = "<< /Type /Page /Contents 4 0 R /Annots [<< /Subtype /Widget /AP << /N 6 0 R >> >>] >>";
        let form = stream(&format!("/Subtype /Form {how}"), "BT (key) Tj ET");
        let p = read(&pdf(&[ROOT, ONE, page, &stream("", "BT (page) Tj ET"), PLAIN, &form])).unwrap();
        assert_eq!((p.text.as_str(), p.complete), ("page", false), "{how}");
    }
    // The table of a font, a font that only knows itself what its codes look like, and a pack of objects.
    let table = stream("/Filter /Crypt", "");
    assert!(!drawn("BT /F1 9 Tf (key) Tj ET", "<< /Type /Font /Subtype /Type1 /ToUnicode 6 0 R >>", &[&table]).complete);
    assert!(!drawn("BT /F1 9 Tf (key) Tj ET", "<< /Type /Font /Subtype /TrueType /FontDescriptor << /FontFile2 9 0 R >> >>", &[]).complete);
    assert!(drawn("BT /F1 9 Tf (key) Tj ET", "<< /Type /Font /Subtype /Type1 /FontDescriptor << /Flags 34 /FontFile 9 0 R >> >>", &[]).complete);
    assert!(!drawn("BT /F1 9 Tf (page) Tj ET", PLAIN, &[&stream("/Type /ObjStm /N 1 /First 4 /Filter /Crypt", "8 0 1")]).complete);
}

/// A scan between typed pages, a picture on a page, and a small one inside of it.
#[test]
fn pictures_are_said() {
    let picture = stream("/Subtype /Image /Filter /DCTDecode", "x");
    assert!(!drawn("BT (page) Tj ET", PLAIN, &[&picture]).pictures);
    assert!(drawn("BT (page) Tj ET /X Do", PLAIN, &[&picture]).pictures);
    assert!(drawn("BT (page) Tj ET BI /W 1 ID x EI", PLAIN, &[]).pictures);
    let two = "<< /Type /Pages /Kids [3 0 R 6 0 R] /Resources << /Font << /F1 5 0 R >> >> >>";
    let p = read(&pdf(&[ROOT, two, PAGE, &stream("", "BT (page) Tj ET"), PLAIN, "<< /Type /Page /Contents 7 0 R >>", &stream("", "0 0 m 9 9 l S")])).unwrap();
    assert_eq!((p.text.as_str(), p.complete, p.pictures), ("page\n\n[Page 2]", true, true));
}

/// Where each object starts, for the table. The first of two with one number is found with `first`.
fn at(b: &[u8], n: usize, first: bool) -> usize {
    let (s, what) = (String::from_utf8_lossy(b).into_owned(), format!("\n{n} 0 obj"));
    1 + if first { s.find(&what) } else { s.rfind(&what) }.unwrap()
}

/// Two texts in one file: this reads one, and the table names the other for everybody else.
#[test]
fn a_table_that_names_other_objects_is_said() {
    let mut b = pdf(&[ROOT, ONE, PAGE, &stream("", "BT (hidden) Tj ET"), PLAIN]);
    b.extend(format!("\n4 0 obj {} endobj\n", stream("", "BT (shown) Tj ET")).as_bytes());
    let table = |first: bool, root: usize| {
        let (mut b, start) = (b.clone(), b.len());
        b.extend(b"xref\n0 6\n0000000000 65535 f \n");
        (1..6).for_each(|n| b.extend(format!("{:010} 00000 n \n", at(&b, n, first)).as_bytes()));
        b.extend(format!("trailer << /Size 6 /Root {root} 0 R >>\nstartxref\n{start}\n%%EOF").as_bytes());
        read(&b).unwrap()
    };
    assert_eq!((table(false, 1).text.as_str(), table(false, 1).complete), ("shown", true));
    assert_eq!((table(true, 1).text.as_str(), table(true, 1).complete), ("shown", false));
    // A place without that object, such as the 0 of one that is not used, is no other text.
    let unused = |place: usize| {
        let mut b = pdf(&[ROOT, ONE, PAGE, &stream("", "BT (x) Tj ET"), PLAIN]);
        b.push(b'\n');
        let start = b.len();
        b.extend(format!("xref\n0 1\n0000000000 65535 f \n5 1\n{place:010} 00000 n \ntrailer << /Root 1 0 R >>\nstartxref\n{start}\n%%EOF").as_bytes());
        read(&b).unwrap().complete
    };
    assert!(unused(0) && unused(30) && unused(9_999_999));
    // The same as a stream, with three bytes for each place.
    let packed = |first: bool| {
        let (mut b, start) = (b.clone(), b.len());
        let rows: Vec<u8> = (1..6).flat_map(|n| { let p = at(&b, n, first); [1, (p >> 8) as u8, p as u8, 0] }).collect();
        b.extend(b"7 0 obj ");
        b.extend(super::tests::packed("/Type /XRef /W [1 2 1] /Index [1 5] /Root 1 0 R", &rows));
        b.extend(format!(" endobj\nstartxref\n{start}\n%%EOF").as_bytes());
        read(&b).unwrap().complete
    };
    assert_eq!((packed(false), packed(true)), (true, false));
    // Two and no table, a table that is not there, and one that goes round.
    assert!(!read(&b).unwrap().complete);
    for end in ["startxref 99999999999999999999", "startxref 3", "startxref"] {
        assert!(!read(&[&pdf(&[ROOT, ONE, PAGE, &stream("", "BT (x) Tj ET"), PLAIN])[..], b"\n", end.as_bytes()].concat()).unwrap().complete, "{end}");
    }
    let mut round = pdf(&[ROOT, ONE, PAGE, &stream("", "BT (x) Tj ET"), PLAIN]);
    let start = round.len() + 1;
    round.extend(format!("\nxref 0 0 trailer << /Root 1 0 R /Prev {start} >> startxref {start}").as_bytes());
    assert!(read(&round).unwrap().complete);
}

/// A font without a number is read again each time it is used.
#[test]
fn many_names_of_a_font_take_no_time() {
    let list = format!("[0 {}]", "/zz ".repeat(400_000));
    let page = "BT << /Encoding 0 >> pop /F1 9 Tf (x) Tj ET ".repeat(60);
    let one = "<< /Type /Pages /Kids [3 0 R] /Resources << /Font << /F1 << /Type /Font /Encoding << /Differences 6 0 R >> >> >> >> >>";
    let began = std::time::Instant::now();
    let _ = read(&pdf(&[ROOT, one, PAGE, &stream("", &page), PLAIN, &list]));
    assert!(began.elapsed().as_secs() < 5, "{:?}", began.elapsed());
}

/// One code can stand for 16 characters, so the text of one string is limited while it grows.
#[test]
fn a_long_string_ends_at_the_limit() {
    let map = stream("", &format!("1 beginbfchar <41> <{}> endbfchar", "4E00".repeat(16)));
    let font = "<< /Type /Font /Subtype /Type1 /ToUnicode 6 0 R >>";
    let p = drawn(&format!("BT /F1 9 Tf (few) Tj ({}) Tj ET", "A".repeat(MAX_TEXT / 40)), font, &[&map]);
    assert!(!p.complete && p.text.len() <= MAX_TEXT, "{}", p.text.len());
}

/// The rest of a very long list is not read. The codes would then look like other letters.
#[test]
fn a_long_list_of_names_is_said() {
    let font = |n: usize| format!("<< /Type /Font /Subtype /Type1 /Encoding << /Differences [{} 65 /s /e /c] >> >>", "0 ".repeat(n));
    let p = |n: usize| drawn("BT /F1 9 Tf (ABC) Tj ET", &font(n), &[]);
    assert_eq!((p(10).text.as_str(), p(10).complete), ("sec", true));
    assert!(!p(1000).complete);
}

/// A stream ends where its length says, for others. The words that end it can be in it, too.
#[test]
fn the_length_of_a_stream_counts() {
    let text = "BT (shown) Tj ET\n% endstream\nBT (more) Tj ET";
    let page = |length: &str| read(&pdf(&[ROOT, ONE, PAGE, &format!("<< /Length {length} >>\nstream\n{text}\nendstream"), PLAIN, "null", &text.len().to_string()])).unwrap();
    for right in [&text.len().to_string(), "7 0 R"] {
        assert_eq!((page(right).text.as_str(), page(right).complete), ("shown more", true), "{right}");
    }
    for wrong in ["8 0 R", "3", "99999", "-1", "6 0 R"] {
        assert!(!page(wrong).complete, "{wrong}");
    }
}

/// Tables that all lead back to a place with much of nothing after it.
#[test]
fn a_chain_of_tables_ends() {
    let mut b = pdf(&[ROOT, ONE, PAGE, &stream("", "BT (x) Tj ET"), PLAIN]);
    let blanks = b.len() + 1;
    b.extend(vec![b' '; 2_000_000]);
    let mut last = 0;
    for i in 0..20_000 {
        let here = b.len() + 1;
        let next = if last > 0 { format!("/XRefStm {last}") } else { String::new() };
        b.extend(format!("\nxref trailer << /Root 1 0 R {next} /Prev {} >>", blanks + i).as_bytes());
        last = here;
    }
    b.extend(format!("\nstartxref {last}").as_bytes());
    let began = std::time::Instant::now();
    assert!(read(&b).unwrap_err().contains("too much work"));
    assert!(began.elapsed().as_secs() < 20, "{:?}", began.elapsed());
}

/// A small packed table can name millions of objects, and each takes room.
#[test]
fn a_table_names_only_so_many_objects() {
    let mut b = pdf(&[ROOT, ONE, PAGE, &stream("", "BT (x) Tj ET"), PLAIN]);
    let start = b.len();
    b.extend(b"7 0 obj ");
    b.extend(packed("/Type /XRef /W [1 1 1] /Root 1 0 R /Filter /FlateDecode", &zipped(&vec![0; 6_000_000])));
    b.extend(format!(" endobj\nstartxref\n{start}\n%%EOF").as_bytes());
    assert!(read(&b).unwrap_err().contains("too much work"));
}
