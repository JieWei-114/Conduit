//! From bits of text with their places on a page to text in reading order: rows, a table's cells
//! in their columns, and a page of two columns one column after the other. A PDF keeps none of
//! this: its text may come as every job title of a table, then every salary.

/// A piece of text where it stands: `x`..`r` across, `y` its middle from the top, `h` its height.
#[derive(Debug, Clone, PartialEq)]
pub struct Bit {
    pub text: String,
    pub x: f64,
    pub r: f64,
    pub y: f64,
    pub h: f64,
}

/// The bits in rows, from the top, each row from the left.
fn rows(mut bits: Vec<Bit>) -> Vec<Vec<Bit>> {
    bits.sort_by(|a, b| a.y.total_cmp(&b.y));
    let mut out: Vec<Vec<Bit>> = vec![];
    for b in bits {
        match out.last_mut() {
            Some(l) if (l.iter().map(|x| x.y).sum::<f64>() / l.len() as f64 - b.y).abs() < b.h.min(l[0].h) * 0.5 => l.push(b),
            _ => out.push(vec![b]),
        }
    }
    out.iter_mut().for_each(|l| l.sort_by(|a, b| a.x.total_cmp(&b.x)));
    out
}

/// Where the space between two columns of running text is, if the page is set that way: most rows
/// with text on both sides hold a long line on each.
fn gutter(rows: &[Vec<Bit>], width: f64) -> Option<f64> {
    let long = |b: &Bit| b.r - b.x > width * 0.25;
    let mut middles: Vec<f64> = rows
        .iter()
        .filter_map(|l| {
            let pair = l.windows(2).find(|w| long(&w[0]) && long(&w[1]) && w[0].r > width * 0.3 && w[1].x < width * 0.7)?;
            Some((pair[0].r.max(width * 0.3) + pair[1].x) / 2.0)
        })
        .collect();
    if middles.len() < 6 {
        return None;
    }
    middles.sort_by(f64::total_cmp);
    let at = middles[middles.len() / 2];
    let both = rows.iter().filter(|l| l.iter().any(|b| b.r <= at) && l.iter().any(|b| b.x >= at)).count();
    (middles.len() * 5 >= both * 2).then_some(at)
}

fn share(a: &Bit, c: (f64, f64)) -> f64 {
    (a.r.min(c.1) - a.x.max(c.0)).max(0.0)
}

/// Rows of cells that stand one under the other: each cell in its column, an empty one kept, so
/// what follows it does not slide into another column.
fn table(rows: &[Vec<Bit>], seen: bool, out: &mut Vec<String>) {
    let most = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut columns: Vec<(f64, f64)> = vec![];
    for l in rows.iter().filter(|l| l.len() == most) {
        if columns.is_empty() {
            columns = l.iter().map(|b| (b.x, b.r)).collect();
            continue;
        }
        for (i, b) in l.iter().enumerate() {
            let alone = columns.iter().enumerate().all(|(j, c)| j == i || share(b, *c) == 0.0);
            if alone && share(b, columns[i]) > 0.0 {
                columns[i] = (columns[i].0.min(b.x), columns[i].1.max(b.r));
            }
        }
    }
    let mut lines: Vec<Vec<String>> = vec![];
    for l in rows {
        let mut cells = vec![String::new(); most];
        for (i, b) in l.iter().enumerate() {
            let middle = (b.x + b.r) / 2.0;
            let far = |c: &(f64, f64)| if share(b, *c) > 0.0 { -share(b, *c) } else { (middle - (c.0 + c.1) / 2.0).abs() };
            let at = if l.len() == most { i } else { (0..most).min_by(|p, q| far(&columns[*p]).total_cmp(&far(&columns[*q]))).unwrap_or(0) };
            if !cells[at].is_empty() {
                cells[at].push(' ');
            }
            cells[at].push_str(&b.text);
        }
        lines.push(cells);
    }
    if seen {
        (0..most).for_each(|c| commas(&mut lines, c));
    }
    out.extend(lines.iter().map(|l| l.join(" | ").trim_end_matches([' ', '|']).to_string()));
}

/// Digits in groups of three, the groups parted by `by`: `3,526`.
fn thousands(s: &str, by: char) -> bool {
    let mut groups = s.split(by);
    let first = groups.next().unwrap_or_default();
    let digits = |g: &str| !g.is_empty() && g.bytes().all(|b| b.is_ascii_digit());
    let rest: Vec<&str> = groups.collect();
    digits(first) && first.len() <= 3 && !rest.is_empty() && rest.iter().all(|g| g.len() == 3 && digits(g))
}

/// In a picture a comma is easily seen as a full stop: `3.526` in a column of `3,002`, `4,775` is
/// 3,526. Only where most of the column says so, and nothing in it is a decimal.
fn commas(lines: &mut [Vec<String>], column: usize) {
    let with = |by: char| lines.iter().filter(|l| thousands(&l[column], by)).count();
    let decimal = lines.iter().any(|l| l[column].contains('.') && l[column].parse::<f64>().is_ok() && !thousands(&l[column], '.'));
    if !decimal && with(',') >= 3 && with(',') > with('.') {
        lines.iter_mut().filter(|l| thousands(&l[column], '.')).for_each(|l| l[column] = l[column].replace('.', ","));
    }
}

fn block(rows: &[Vec<Bit>], seen: bool, out: &mut Vec<String>) {
    let mut at = 0;
    while at < rows.len() {
        let end = rows[at..].iter().position(|l| l.len() < 2).map_or(rows.len(), |n| at + n);
        if end == at {
            out.push(rows[at][0].text.clone());
            at += 1;
        } else {
            table(&rows[at..end], seen, out);
            at = end;
        }
    }
}

/// A page's text in the order a person reads it; `seen`: it was read from a picture.
pub fn page(bits: Vec<Bit>, width: f64, seen: bool) -> String {
    let bits: Vec<Bit> = bits.into_iter().filter(|b| !b.text.trim().is_empty()).collect();
    let whole = rows(bits.clone());
    let mut out = vec![];
    match gutter(&whole, width) {
        None => block(&whole, seen, &mut out),
        Some(at) => {
            // what crosses the middle (a title, a wide table) parts the page: above it both
            // columns are read, then it, then what is below
            let mut cuts: Vec<&Bit> = bits.iter().filter(|b| b.x < at && b.r > at + b.h * 0.5).collect();
            cuts.sort_by(|a, b| a.y.total_cmp(&b.y));
            let mut from = f64::MIN;
            for to in cuts.iter().map(|b| b.y).chain([f64::MAX]) {
                for left in [true, false] {
                    let side = bits.iter().filter(|b| b.y > from && b.y <= to && !cuts.contains(b) && ((b.x + b.r) / 2.0 < at) == left);
                    block(&rows(side.cloned().collect()), seen, &mut out);
                }
                out.extend(cuts.iter().filter(|b| b.y == to).map(|b| b.text.clone()));
                from = to;
            }
        }
    }
    out.join("\n")
}

/// A page photographed or scanned a little crooked, set straight: `y` moved by the middle slope
/// of its long lines (`rise` of each: how much lower it ends than it begins, over its width).
pub fn straighten(bits: &mut [Bit], mut slopes: Vec<f64>) {
    if slopes.is_empty() {
        return;
    }
    slopes.sort_by(f64::total_cmp);
    let tilt = slopes[slopes.len() / 2];
    bits.iter_mut().for_each(|b| b.y -= tilt * b.x);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(text: &str, x: f64, y: f64) -> Bit {
        Bit { text: text.into(), x, r: x + text.chars().count() as f64 * 6.0, y, h: 10.0 }
    }

    #[test]
    fn an_empty_cell_stays_empty_and_the_next_one_stays_in_its_column() {
        // the paper's table: one model has only the second of two scores
        let t = page(
            vec![b("Model", 0.0, 0.0), b("EN-DE", 200.0, 0.0), b("EN-FR", 260.0, 0.0), b("ByteNet", 0.0, 20.0), b("23.75", 200.0, 21.0), b("39.2", 262.0, 40.0), b("Deep-Att", 0.0, 40.0), b("GNMT", 0.0, 60.0), b("24.6", 202.0, 60.0), b("39.92", 260.0, 61.0)],
            600.0,
            false,
        );
        assert_eq!(t, "Model | EN-DE | EN-FR\nByteNet | 23.75\nDeep-Att |  | 39.2\nGNMT | 24.6 | 39.92");
    }

    #[test]
    fn two_columns_of_text_are_read_one_after_the_other_a_wide_title_first() {
        let line = "about thirty letters in a line";
        let mut bits = vec![b("A title that runs across the whole page, over both of its columns of text", 60.0, 0.0)];
        for i in 0..8 {
            bits.push(b(&format!("{line} L{i}"), 0.0, 20.0 + i as f64 * 15.0));
            bits.push(b(&format!("{line} R{i}"), 300.0, 21.0 + i as f64 * 15.0));
        }
        let t = page(bits, 520.0, false);
        let place = |s: &str| t.find(s).unwrap_or_else(|| panic!("{s} is not in {t}"));
        assert!(place("A title") < place("L0") && place("L7") < place("R0") && place("R0") < place("R7"), "{t}");
    }

    #[test]
    fn a_crooked_page_keeps_its_rows() {
        let mut bits: Vec<Bit> = (0..5).flat_map(|i| [b("name", 0.0, i as f64 * 14.0), b("1,633", 500.0, i as f64 * 14.0 + 10.0)]).collect();
        straighten(&mut bits, vec![0.02, 0.021, 0.019]);
        assert_eq!(page(bits, 600.0, true), ["name | 1,633"; 5].join("\n"));
    }

    #[test]
    fn a_comma_seen_as_a_full_stop_is_set_right_only_where_the_column_shows_it() {
        let column = |v: &[&str], seen| page(v.iter().enumerate().flat_map(|(i, n)| [b("name", 0.0, i as f64 * 14.0), b(n, 100.0, i as f64 * 14.0)]).collect(), 600.0, seen);
        assert!(column(&["1,633", "3,002", "4,775", "3.526"], true).ends_with("name | 3,526"));
        assert!(column(&["1,633", "3,002", "4,775", "3.526"], false).ends_with("3.526"), "a PDF's own text is never changed");
        assert!(column(&["1,633", "3,002", "4,775", "3.526", "0.5"], true).contains("3.526"), "there are decimals in it");
        assert!(column(&["1.633", "3.002", "4,775"], true).contains("1.633"), "most of it says otherwise");
    }
}
