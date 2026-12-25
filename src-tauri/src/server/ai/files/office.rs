//! Word, Excel, CSV and plain text.

use std::collections::BTreeMap;
use std::io::{Cursor, Read};

use calamine::{Data, Reader};
use quick_xml::events::{BytesStart, Event};

use super::Page;

/// A page of these files (which have none of their own that we know) holds about this much text.
const PAGE: usize = 2500;
/// Nothing in an office file unpacks to more than this: a small file made to unpack to
/// gigabytes is refused.
const UNPACKED: u64 = 300 * 1024 * 1024;
/// A sheet with more columns than this is written as `column: value`, so a value far along its
/// row still says what it is.
const WIDE: usize = 12;

fn page(label: String, text: String) -> Page {
    Page { label, text, seen: false }
}

// ---------- plain text ----------

pub fn text(bytes: &[u8]) -> Result<Vec<Page>, String> {
    let all = written(bytes)?;
    let mut out = vec![];
    let (mut part, mut from) = (String::new(), 1);
    let last = all.lines().count();
    for (i, l) in all.lines().enumerate() {
        if !part.is_empty() && part.len() + l.len() > PAGE {
            out.push(page(format!("lines {from}–{i}"), std::mem::take(&mut part)));
            from = i + 1;
        }
        // one line may be a whole file (JSON without line breaks): it is cut into pages too
        if l.len() > 2 * PAGE {
            let letters: Vec<char> = l.chars().collect();
            let pieces = letters.chunks(PAGE);
            let of = pieces.len();
            out.extend(pieces.enumerate().map(|(n, p)| page(format!("line {}, part {} of {of}", i + 1, n + 1), p.iter().collect())));
            from = i + 2;
            continue;
        }
        part.push_str(l);
        part.push('\n');
    }
    if !part.trim().is_empty() {
        out.push(page(format!("lines {from}–{last}"), part));
    }
    Ok(out)
}

/// Whether a page's line goes on in the next one (`line 3, part 1 of 2`, as [`text`] names it).
pub fn goes_on(label: &str) -> bool {
    let part = label.strip_prefix("line ").and_then(|l| l.split_once(", part ")).and_then(|(_, p)| p.split_once(" of "));
    part.is_some_and(|(n, of)| n != of)
}

/// Text in UTF-8, or UTF-16 as Windows and Excel write it.
fn written(bytes: &[u8]) -> Result<String, String> {
    let wide = |f: fn([u8; 2]) -> u16| String::from_utf16_lossy(&bytes[2..].chunks_exact(2).map(|c| f([c[0], c[1]])).collect::<Vec<_>>());
    match bytes {
        [0xFF, 0xFE, ..] => Ok(wide(u16::from_le_bytes)),
        [0xFE, 0xFF, ..] => Ok(wide(u16::from_be_bytes)),
        _ if bytes.contains(&0) => Err("this is not a text file".into()),
        _ => match std::str::from_utf8(bytes) {
            Ok(t) => Ok(t.trim_start_matches('\u{feff}').to_string()),
            Err(_) => Err("the text is not in UTF-8: open it in an editor and save it as UTF-8".into()),
        },
    }
}

// ---------- Word ----------

fn part(zip: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<String> {
    let f = zip.by_name(name).ok()?;
    let mut s = String::new();
    f.take(UNPACKED).read_to_string(&mut s).ok()?;
    Some(s)
}

fn attr(e: &BytesStart, name: &[u8]) -> Option<String> {
    e.attributes().flatten().find(|a| a.key.local_name().as_ref() == name).map(|a| String::from_utf8_lossy(&a.value).to_string())
}

/// A Word file by its sections (it does not say where its pages end: that is worked out when it
/// is shown): each heading starts one, a table is a row to a line.
pub fn word(bytes: &[u8]) -> Result<Vec<Page>, String> {
    let bad = |_| "the file is damaged, or is not a Word file".to_string();
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(bad)?;
    let body = part(&mut zip, "word/document.xml").ok_or("the file is damaged, or is not a Word file")?;
    // the styles that are headings, by id: their names are the same in every language
    let mut headings: Vec<String> = vec![];
    if let Some(styles) = part(&mut zip, "word/styles.xml") {
        let mut r = quick_xml::Reader::from_str(&styles);
        let mut style = String::new();
        loop {
            match r.read_event() {
                Ok(Event::Start(e)) if e.local_name().as_ref() == b"style" => style = attr(&e, b"styleId").unwrap_or_default(),
                Ok(Event::Empty(e)) if e.local_name().as_ref() == b"name" => {
                    let n = attr(&e, b"val").unwrap_or_default().to_lowercase();
                    if n.starts_with("heading ") || n == "title" {
                        headings.push(style.clone());
                    }
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }
    }
    // (heading?, text) for each paragraph or row
    let mut lines: Vec<(bool, String)> = vec![];
    let mut tables: Vec<Vec<String>> = vec![]; // the open tables' current rows, the innermost last
    let (mut para, mut heading, mut inside) = (String::new(), false, false);
    let mut outer: Vec<(String, bool)> = vec![]; // paragraphs a text box stands in, still open
    let mut r = quick_xml::Reader::from_str(&body);
    loop {
        match r.read_event().map_err(|e| format!("the Word file is damaged ({e})"))? {
            Event::Start(e) | Event::Empty(e) if matches!(e.local_name().as_ref(), b"tab" | b"br" | b"pStyle") => match e.local_name().as_ref() {
                b"pStyle" => heading = attr(&e, b"val").is_some_and(|v| headings.contains(&v)),
                _ => para.push(' '),
            },
            Event::Start(e) => match e.local_name().as_ref() {
                b"p" => {
                    outer.push((std::mem::take(&mut para), heading));
                    heading = false;
                }
                // a text box again, for older programs
                b"Fallback" => {
                    r.read_to_end(e.name()).map_err(|e| format!("the Word file is damaged ({e})"))?;
                }
                b"t" => inside = true,
                b"tbl" => tables.push(vec![]),
                b"tr" => tables.last_mut().map(Vec::clear).unwrap_or_default(),
                b"tc" => tables.last_mut().map(|t| t.push(String::new())).unwrap_or_default(),
                _ => {}
            },
            Event::Text(t) if inside => para.push_str(&t.decode().unwrap_or_default()),
            Event::GeneralRef(g) if inside => match g.resolve_char_ref() {
                Ok(Some(c)) => para.push(c),
                _ => para.push_str(quick_xml::escape::resolve_predefined_entity(&String::from_utf8_lossy(&g)).unwrap_or("")),
            },
            Event::End(e) => match e.local_name().as_ref() {
                b"t" => inside = false,
                b"p" => {
                    let t = std::mem::take(&mut para);
                    let t = t.trim();
                    match tables.last_mut().and_then(|row| row.last_mut()) {
                        Some(cell) if !t.is_empty() => {
                            if !cell.is_empty() {
                                cell.push(' ');
                            }
                            cell.push_str(t);
                        }
                        Some(_) => {}
                        None if !t.is_empty() => lines.push((heading, t.to_string())),
                        None => {}
                    }
                    (para, heading) = outer.pop().unwrap_or_default();
                }
                b"tr" => {
                    let row = tables.last().map(|c| c.join(" | ")).unwrap_or_default();
                    if row.chars().any(char::is_alphanumeric) {
                        lines.push((false, row));
                    }
                }
                b"tbl" => {
                    tables.pop();
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    let mut out: Vec<Page> = vec![];
    let (mut name, mut text) = ("Beginning".to_string(), String::new());
    let mut close = |name: &str, text: &mut String| {
        if !text.trim().is_empty() {
            out.push(page(name.to_string(), std::mem::take(text)));
        }
        text.clear();
    };
    for (head, l) in lines {
        // a new section, unless the one before is only a line or two: they are read together
        if (head && text.len() > PAGE / 5) || (!text.is_empty() && text.len() + l.len() > PAGE * 2) {
            close(&name, &mut text);
        }
        if head {
            if text.is_empty() {
                name = super::super::panel::clip(&l, 60);
            }
            text.push_str("# ");
        }
        text.push_str(&l);
        text.push('\n');
    }
    close(&name, &mut text);
    if out.is_empty() {
        return Err("the Word file has no text".into());
    }
    Ok(out)
}

// ---------- Excel, CSV ----------

pub fn sheets(name: &str, bytes: &[u8]) -> Result<Vec<Page>, String> {
    let end = name.rsplit('.').next().unwrap_or_default().to_lowercase();
    let mut out = vec![];
    if end == "csv" || end == "tsv" {
        sheet_from("", &separated(&written(bytes)?, end == "tsv"), 0, &mut out);
    } else {
        if bytes.starts_with(b"PK") {
            unpacks_small(bytes)?;
        }
        let mut book = calamine::open_workbook_auto_from_rs(Cursor::new(bytes)).map_err(|e| format!("the file is damaged, asks for a password, or is not an Excel file ({e})"))?;
        for s in book.sheet_names() {
            match book.worksheet_range(&s) {
                Ok(range) => {
                    let rows: Vec<Vec<Cell>> = range.rows().map(|r| r.iter().map(Cell::of).collect()).collect();
                    sheet_from(&s, &rows, range.start().map_or(0, |s| s.0 as usize), &mut out);
                }
                // said where its rows would be: an answer must not take it for not being there
                Err(e) => out.push(page(s.clone(), format!("The sheet \"{s}\" could not be read ({e}). What is in it is not known here."))),
            }
        }
    }
    if out.is_empty() {
        return Err("the file has no rows".into());
    }
    Ok(out)
}

/// Whether an Office file (a zip) stays under [`UNPACKED`], counted as it unpacks: the sizes a zip
/// states itself may be wrong.
fn unpacks_small(bytes: &[u8]) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| "the file is damaged, or is not an Excel file")?;
    let mut left = UNPACKED;
    for i in 0..zip.len() {
        let f = zip.by_index(i).map_err(|_| "the file is damaged, or asks for a password")?;
        left -= std::io::copy(&mut f.take(left), &mut std::io::sink()).map_err(|_| "the file is damaged")?;
        if left == 0 {
            return Err("the Excel file unpacks to over 300 MB: save the part you need as its own file".into());
        }
    }
    Ok(())
}

/// A cell as the file shows it, and its number where it is one: what is quoted is never a number
/// worked over.
#[derive(Clone, Default)]
struct Cell {
    text: String,
    n: Option<f64>,
}
impl Cell {
    fn of(d: &Data) -> Self {
        let text = match d {
            Data::Empty | Data::Error(_) => String::new(),
            Data::Float(n) => number(*n),
            Data::DateTime(d) => d.as_datetime().map_or_else(|| number(d.as_f64()), |t| t.format("%Y-%m-%d %H:%M").to_string().trim_end_matches(" 00:00").to_string()),
            d => d.to_string().split_whitespace().collect::<Vec<_>>().join(" "),
        };
        let n = match d {
            Data::Float(n) => Some(*n),
            Data::Int(n) => Some(*n as f64),
            _ => None,
        };
        Cell { text, n }
    }

    /// One of a CSV. `comma`: its commas are decimal ones, as where `;` parts the cells.
    fn written(s: &str, comma: bool) -> Self {
        let text = s.split_whitespace().collect::<Vec<_>>().join(" ");
        let n = figure(&text, comma);
        Cell { text, n }
    }
}

/// The number a CSV's cell is, when it is certainly one: no phone or card number, no id.
fn figure(s: &str, comma: bool) -> Option<f64> {
    let (group, point) = if comma { ('.', ',') } else { (',', '.') };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let bare = s.strip_prefix('-').unwrap_or(s);
    let (whole, part) = bare.split_once(point).map_or((bare, None), |(w, p)| (w, Some(p)));
    if part.is_some_and(|p| !digits(p)) {
        return None;
    }
    let mut groups = whole.split(group);
    let first = groups.next()?;
    let rest: Vec<&str> = groups.collect();
    // `1,250` where a comma is a decimal one, `1.250` where a point is: read as that
    let fits = digits(first) && (rest.is_empty() || (first.len() <= 3 && rest.iter().all(|g| g.len() == 3 && digits(g))));
    let whole = whole.replace(group, "");
    if !fits || whole.len() > 15 || (whole.len() > 1 && whole.starts_with('0')) {
        return None;
    }
    format!("{}{whole}.{}", if bare.len() < s.len() { "-" } else { "" }, part.unwrap_or("0")).parse().ok()
}

fn separated(text: &str, tabs: bool) -> Vec<Vec<Cell>> {
    let first = text.lines().next().unwrap_or_default();
    let by = if tabs {
        '\t'
    } else {
        [',', ';', '\t'].into_iter().max_by_key(|c| (first.matches(*c).count(), *c == ',')).unwrap_or(',')
    };
    let (mut rows, mut row, mut cell, mut quoted) = (vec![], vec![], String::new(), false);
    let value = |s: String| Cell::written(&s, by == ';');
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' if quoted && it.peek() == Some(&'"') => {
                it.next();
                cell.push('"');
            }
            '"' if quoted || cell.trim().is_empty() => quoted = !quoted,
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(value(std::mem::take(&mut cell)));
                rows.push(std::mem::take(&mut row));
            }
            c if c == by && !quoted => row.push(value(std::mem::take(&mut cell))),
            c => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(value(cell));
        rows.push(row);
    }
    rows
}

/// As Excel shows it: 15 digits are all it keeps.
fn number(n: f64) -> String {
    let n: f64 = format!("{n:.14e}").parse().unwrap_or(n);
    if n == 0.0 { "0".into() } else { n.to_string() }
}

/// A sheet as pages of rows, each under its column names, after what its columns add up to: a
/// total over 700 rows is worked out here, not left to a language model's arithmetic.
fn sheet_from(name: &str, rows: &[Vec<Cell>], first: usize, out: &mut Vec<Page>) {
    let filled = |r: &Vec<Cell>| r.iter().filter(|c| !c.text.is_empty()).count();
    let most = rows.iter().map(filled).max().unwrap_or(0);
    if most == 0 {
        return;
    }
    let called = |s: &str| if name.is_empty() { s.to_string() } else { format!("{name}, {s}") };
    // the column names: the first row about as full as the fullest, above it only titles
    let head = rows.iter().take(30).position(|r| filled(r) * 10 >= most * 7).unwrap_or(0);
    let names: Vec<String> = rows[head].iter().enumerate().map(|(i, c)| Some(c.text.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("column {}", i + 1))).collect();
    let above: String = rows[..head].iter().map(|r| r.iter().map(|c| c.text.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" | ")).filter(|l| !l.is_empty()).map(|l| l + "\n").collect();
    let data = &rows[head + 1..];
    sums(&called("totals"), &names, data, out);
    let wide = names.len() > WIDE;
    let top = if wide { above.clone() } else { format!("{above}{}\n", names.join(" | ")) };
    let (mut text, mut from) = (String::new(), 0);
    let row_number = |i: usize| first + head + 2 + i;
    for (i, r) in data.iter().enumerate() {
        let cells: Vec<&str> = r.iter().map(|c| c.text.as_str()).collect();
        if cells.iter().all(|c| c.is_empty()) {
            continue;
        }
        let line = if wide {
            cells.iter().enumerate().filter(|(_, c)| !c.is_empty()).map(|(j, c)| format!("{}: {c}", names.get(j).map_or("", |n| n.as_str()))).collect::<Vec<_>>().join(", ")
        } else {
            cells.join(" | ")
        };
        if !text.is_empty() && text.len() + line.len() > PAGE {
            out.push(page(called(&format!("rows {}–{}", row_number(from), row_number(i - 1))), format!("{top}{text}")));
            text.clear();
        }
        if text.is_empty() {
            from = i;
        }
        text.push_str(&line);
        text.push('\n');
    }
    if !text.is_empty() {
        out.push(page(called(&format!("rows {}–{}", row_number(from), row_number(data.len() - 1))), format!("{top}{text}")));
    }
}

/// Whether a row is the sheet's own total: counted with the others, every sum would be double.
fn is_total(r: &[Cell]) -> bool {
    r.iter().any(|c| {
        let t = c.text.to_lowercase();
        ["total", "totals", "grand total", "subtotal", "sub-total", "sub total", "sum", "合计", "总计", "小计", "总和", "合計", "總計", "小計"].contains(&t.trim_end_matches([':', '：']).trim())
    })
}

/// The sum of each column of numbers, in all and for each value of a column of a few words.
fn sums(label: &str, names: &[String], data: &[Vec<Cell>], out: &mut Vec<Page>) {
    let num = |r: &Vec<Cell>, i: usize| r.get(i).and_then(|c| c.n);
    let (own, rows): (Vec<&Vec<Cell>>, Vec<&Vec<Cell>>) = data.iter().filter(|r| r.iter().any(|c| !c.text.is_empty())).partition(|r| is_total(r));
    if rows.len() < 5 {
        return;
    }
    let mostly = |i: usize| rows.iter().filter(|r| num(r, i).is_some()).count() * 10 >= rows.len() * 8;
    let year = |i: usize| rows.iter().filter_map(|r| num(r, i)).all(|n| n.fract() == 0.0 && (1900.0..2101.0).contains(&n));
    let figures: Vec<usize> = (0..names.len()).filter(|i| mostly(*i) && !year(*i)).take(WIDE).collect();
    if figures.is_empty() {
        return;
    }
    let line = |of: &[&Vec<Cell>]| figures.iter().map(|i| number((of.iter().filter_map(|r| num(r, *i)).sum::<f64>() * 100.0).round() / 100.0)).collect::<Vec<_>>().join(" | ");
    let heads = figures.iter().map(|i| names[*i].clone()).collect::<Vec<_>>().join(" | ");
    let mut note = if own.is_empty() { String::new() } else { format!("Left out: {} of the sheet's own total rows.\n", own.len()) };
    for i in &figures {
        let odd: Vec<&str> = rows.iter().filter_map(|r| r.get(*i)).filter(|c| c.n.is_none() && !c.text.is_empty()).map(|c| c.text.as_str()).collect();
        if !odd.is_empty() {
            note += &format!("Not counted in {}, being no numbers: {} cells ({}).\n", names[*i], odd.len(), super::super::panel::clip(&odd.join(", "), 100));
        }
    }
    out.push(page(label.to_string(), format!("Sums over all {} rows, worked out by Conduit:\nrows | {heads}\n{} | {}\n{note}", rows.len(), rows.len(), line(&rows))));
    for (g, name) in names.iter().enumerate() {
        let mut by: BTreeMap<String, Vec<&Vec<Cell>>> = BTreeMap::new();
        for r in &rows {
            by.entry(r.get(g).map(|c| c.text.clone()).unwrap_or_default()).or_default().push(r);
            if by.len() > 40 {
                break;
            }
        }
        // a column that groups the rows: a few values, each on several of them
        if figures.contains(&g) || !(2..=40).contains(&by.len()) || by.len() * 3 > rows.len() {
            continue;
        }
        let lines: String = by.iter().map(|(k, of)| format!("{} | {} | {}\n", if k.is_empty() { "(empty)" } else { k }, of.len(), line(of))).collect();
        out.push(page(format!("{label} by {name}"), format!("Sums by {name}, over all {} rows, worked out by Conduit:\n{name} | rows | {heads}\n{lines}", rows.len())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_is_quoted_as_written_and_summed_only_when_it_is_a_number() {
        let csv = "order;phone;city;pay\n6217001234567890123;+60123456789;KL;12,50\n12e4;0123;KL;1.250,00\n1;1;KL;7\n2;1;KL;1\n3;1;KL;1\nTotal;;;1.271,50\n";
        let p = sheets("a.csv", csv.as_bytes()).unwrap();
        let (sum, rows) = (&p[0].text, &p.last().unwrap().text);
        assert!(sum.contains("\n5 | 1271.5\n") && sum.contains("own total rows"), "{sum}");
        assert!(rows.contains("6217001234567890123 | +60123456789 | KL | 12,50\n12e4 | 0123 | KL | 1.250,00"), "{rows}");
        for (s, comma, n) in [("1,250.50", false, Some(1250.5)), ("-3", false, Some(-3.0)), ("12,50", false, None), ("1,2,3", false, None), ("007", false, None), ("0.5", false, Some(0.5)), ("1.5", true, None), ("", false, None), ("-", false, None)] {
            assert_eq!(figure(s, comma), n, "{s}");
        }
        assert_eq!([number(0.1 + 0.2), number(0.0000001), number(-0.0), number(3526.0)], ["0.3", "0.0000001", "0", "3526"]);
    }
}
