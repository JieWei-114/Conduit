//! What a file says, page by page: PDF, a scan or photo, Word, Excel, plain text. All of it is
//! read on this Mac. A page is what an answer can point to: a PDF's page, a sheet's rows, a
//! document's section.

pub mod draw;
pub mod engines;
pub mod layout;
#[cfg(target_os = "macos")]
mod mac;
pub mod office;
pub mod search;
pub mod web;

/// One page of a file.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    /// what the user finds it by in the file: `p. 16`, `Sheet1, rows 2–40`, `Tables`
    pub label: String,
    pub text: String,
    /// read from a picture: a letter or number in it may be wrong
    pub seen: bool,
}

/// What a file is, by its name (its content is what is read, whatever the name says).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Pdf,
    Picture,
    Word,
    Sheet,
    Text,
    /// pages from the web, as `web::Got` keeps them
    Web,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Pdf => "pdf",
            Kind::Picture => "picture",
            Kind::Word => "word",
            Kind::Sheet => "sheet",
            Kind::Text => "text",
            Kind::Web => "web",
        }
    }
}

pub fn kind(name: &str) -> Result<Kind, String> {
    let end = name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    Ok(match end.as_str() {
        "pdf" => Kind::Pdf,
        "png" | "jpg" | "jpeg" | "heic" | "heif" | "tif" | "tiff" | "webp" | "gif" | "bmp" => Kind::Picture,
        "docx" | "docm" => Kind::Word,
        "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" | "csv" | "tsv" => Kind::Sheet,
        "txt" | "md" | "markdown" | "log" | "json" | "yaml" | "yml" | "toml" | "xml" => Kind::Text,
        "html" | "htm" | "webpage" => Kind::Web,
        "doc" => return Err("an old Word file (.doc): open it in Word or Pages and save it as .docx".into()),
        "" => return Err("a file without an ending: Conduit cannot tell what it is".into()),
        e => return Err(format!("Conduit does not read .{e} files: PDF, pictures, Word (.docx), Excel, CSV and plain text it does")),
    })
}

/// Read `bytes`, giving each page to `each` as it is done, with how many there are. `each`
/// answers whether to go on.
pub fn read(name: &str, bytes: &[u8], each: &mut dyn FnMut(Page, usize) -> bool) -> Result<(), String> {
    let all = match kind(name)? {
        #[cfg(target_os = "macos")]
        Kind::Pdf => {
            let pdf = mac::Pdf::open(bytes)?;
            let mut bad = 0;
            for n in 0..pdf.pages() {
                // one that cannot be read is said to be there, and the others are read
                let p = pdf.read(n).or_else(|e| {
                    bad += 1;
                    if bad == pdf.pages() { Err(e) } else { Ok(Page { label: format!("p. {}", n + 1), text: format!("(This page could not be read: {e})"), seen: true }) }
                })?;
                if !each(p, pdf.pages()) {
                    break;
                }
            }
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        Kind::Picture => vec![mac::photo(bytes)?],
        #[cfg(not(target_os = "macos"))]
        Kind::Pdf | Kind::Picture => return Err("PDFs and pictures are read on a Mac only".into()),
        Kind::Word => office::word(bytes)?,
        Kind::Sheet => office::sheets(name, bytes)?,
        Kind::Text => office::text(bytes)?,
        // one saved from a browser is its HTML alone
        Kind::Web if !name.ends_with(".webpage") => {
            let one = web::Got { url: String::new(), html: String::from_utf8_lossy(bytes).to_string(), drawn: false };
            web::pages(&serde_json::to_vec(&[one]).map_err(|e| e.to_string())?)?
        }
        Kind::Web => web::pages(bytes)?,
    };
    let of = all.len();
    for p in all {
        if !each(p, of) {
            break;
        }
    }
    Ok(())
}

/// Page `n` (from 0) of a PDF or picture as it looks, a JPEG.
pub fn picture(name: &str, bytes: &[u8], n: usize) -> Result<Vec<u8>, String> {
    match kind(name)? {
        #[cfg(target_os = "macos")]
        Kind::Pdf => mac::Pdf::open(bytes)?.picture(n),
        #[cfg(target_os = "macos")]
        Kind::Picture => mac::photo_picture(bytes),
        _ => Err("only a PDF's page or a picture can be shown".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reading exam on real files, kept outside the repository: every page's text goes to
    /// `CONDUIT_READ_OUT`, one JSON file for each file in `CONDUIT_READ`.
    #[test]
    #[ignore]
    fn read_a_folder() {
        let (Ok(from), Ok(to)) = (std::env::var("CONDUIT_READ"), std::env::var("CONDUIT_READ_OUT")) else { return };
        std::thread::scope(|s| {
            for f in std::fs::read_dir(from).unwrap().flatten() {
                let to = &to;
                s.spawn(move || {
                    let name = f.file_name().to_string_lossy().to_string();
                    let began = std::time::Instant::now();
                    let mut pages = vec![];
                    let done = read(&name, &std::fs::read(f.path()).unwrap(), &mut |p, _| {
                        pages.push(serde_json::json!({ "label": p.label, "text": p.text, "seen": p.seen }));
                        true
                    });
                    println!("{name}: {} pages in {:.1} s {}", pages.len(), began.elapsed().as_secs_f32(), done.err().unwrap_or_default());
                    std::fs::write(format!("{to}/{name}.json"), serde_json::to_string_pretty(&pages).unwrap()).unwrap();
                });
            }
        });
    }
}
