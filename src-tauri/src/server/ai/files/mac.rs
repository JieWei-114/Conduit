//! PDFs and pictures, read by what macOS has built in (PDFKit, Vision): on this Mac, nothing sent.

use objc2::rc::{autoreleasepool, Retained};
use objc2::{AnyThread, Message};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSRange, NSString};
use objc2_pdf_kit::{PDFDisplayBox, PDFDocument, PDFPage};
use objc2_vision::{VNImageRequestHandler, VNRecognizeTextRequest, VNRequest, VNRequestTextRecognitionLevel};

use super::layout::{self, Bit};
use super::Page;

/// A page is made a picture at this many dots to the inch: enough for small print.
const DOTS: f64 = 300.0;
/// The most dots along a side (a poster, a phone's photo).
const SIDE: f64 = 4200.0;
/// Fewer letters than this in a page's own text: it is a picture of a page.
const OWN_TEXT: usize = 20;
/// A page is seen whole, then again in parts this many across and down: a small number alone in
/// a narrow column is missed in the whole (of 106 numbers in a scanned table 35 were read, with
/// the parts 93).
const PARTS: (usize, usize) = (4, 3);

pub struct Pdf(Retained<PDFDocument>);

impl Pdf {
    pub fn open(bytes: &[u8]) -> Result<Self, String> {
        let doc = unsafe { PDFDocument::initWithData(PDFDocument::alloc(), &NSData::with_bytes(bytes)) };
        let doc = doc.ok_or("the file is damaged, or is not a PDF")?;
        if unsafe { doc.isLocked() } {
            return Err("the PDF asks for a password: save a copy without one and add that".into());
        }
        if unsafe { doc.pageCount() } == 0 {
            return Err("the PDF has no page that can be read: it is damaged or cut short".into());
        }
        Ok(Pdf(doc))
    }

    pub fn pages(&self) -> usize {
        unsafe { self.0.pageCount() }
    }

    /// Page `n`, from 0.
    pub fn read(&self, n: usize) -> Result<Page, String> {
        autoreleasepool(|_| {
            let page = unsafe { self.0.pageAtIndex(n) }.ok_or("the page is missing")?;
            let label = format!("p. {}", n + 1);
            let own = unsafe { page.string() }.map(|s| s.to_string()).unwrap_or_default();
            if own.chars().filter(|c| c.is_alphanumeric()).count() >= OWN_TEXT {
                return Ok(Page { label, text: own_text(&page), seen: false });
            }
            Ok(Page { label, text: see(&*draw(&page, DOTS)?)?, seen: true })
        })
    }
}

impl Pdf {
    /// Page `n`, from 0, as it looks.
    pub fn picture(&self, n: usize) -> Result<Vec<u8>, String> {
        autoreleasepool(|_| {
            let page = unsafe { self.0.pageAtIndex(n) }.ok_or("the page is missing")?;
            jpeg(&*draw(&page, 130.0)?)
        })
    }
}

fn jpeg(image: &CGImage) -> Result<Vec<u8>, String> {
    use objc2_core_foundation::{CFMutableData, CFString};
    use objc2_image_io::CGImageDestination;
    let to = CFMutableData::new(None, 0).ok_or("no memory for the picture")?;
    let out = unsafe { CGImageDestination::with_data(&to, &CFString::from_static_str("public.jpeg"), 1, None) }.ok_or("the picture could not be made")?;
    unsafe {
        out.add_image(image, None);
        out.finalize().then(|| to.to_vec()).ok_or_else(|| "the picture could not be made".into())
    }
}

/// The page's own text, each word where it stands.
fn own_text(page: &PDFPage) -> String {
    let area = unsafe { page.boundsForBox(PDFDisplayBox::MediaBox) };
    let turned = turn(page);
    let mut bits: Vec<Bit> = vec![];
    let Some(all) = (unsafe { page.selectionForRect(area) }) else { return String::new() };
    let Some(whole) = (unsafe { page.string() }) else { return String::new() };
    for line in unsafe { all.selectionsByLine() } {
        for i in 0..unsafe { line.numberOfTextRangesOnPage(page) } {
            let range = unsafe { line.rangeAtIndex_onPage(i, page) };
            if range.location + range.length > whole.length() {
                continue;
            }
            for (text, r) in words(&whole, range) {
                let Some(w) = (unsafe { page.selectionForRange(r) }) else { continue };
                let q = unsafe { w.boundsForPage(page) };
                // from the page's own corner, then as the page is seen, from the top
                let (l, b, w, h) = (q.origin.x - area.origin.x, q.origin.y - area.origin.y, q.size.width, q.size.height);
                let (x, y, w, h) = match turned {
                    90 => (b, l + w / 2.0, h, w),
                    180 => (area.size.width - l - w, b + h / 2.0, w, h),
                    270 => (area.size.height - b - h, area.size.width - l - w / 2.0, h, w),
                    _ => (l, area.size.height - b - h / 2.0, w, h),
                };
                match bits.last_mut() {
                    // the next word of the same phrase: a space's width away, on the same line
                    Some(b) if (b.y - y).abs() < h.min(b.h) * 0.5 && x >= b.r - h && x - b.r < h.max(b.h) * 0.8 => {
                        b.text.push(' ');
                        b.text.push_str(&text);
                        b.r = b.r.max(x + w);
                    }
                    _ => bits.push(Bit { text, x, r: x + w, y, h }),
                }
            }
        }
    }
    layout::page(bits, seen_size(page, area.size).0, false)
}

/// How far a page is turned when it is shown, clockwise: 0, 90, 180 or 270. Its text and its box
/// are given as if it were not.
fn turn(page: &PDFPage) -> isize {
    (unsafe { page.rotation() }).rem_euclid(360)
}

/// Its width and height as it is shown.
fn seen_size(page: &PDFPage, size: CGSize) -> (f64, f64) {
    if turn(page) % 180 == 0 { (size.width, size.height) } else { (size.height, size.width) }
}

/// The words in `range` of a page's text, each with its place in it (counted as `NSString` does).
fn words(whole: &NSString, range: NSRange) -> Vec<(String, NSRange)> {
    let text = whole.substringWithRange(range).to_string();
    let mut out: Vec<(String, NSRange)> = vec![];
    let (mut at, mut open) = (range.location, false);
    for c in text.chars() {
        let len = c.len_utf16();
        if c.is_whitespace() || c.is_control() {
            open = false;
        } else if open {
            let w = out.last_mut().expect("a word is open");
            w.0.push(c);
            w.1.length += len;
        } else {
            out.push((c.to_string(), NSRange { location: at, length: len }));
            open = true;
        }
        at += len;
    }
    out
}

fn draw(page: &PDFPage, dots: f64) -> Result<objc2_core_foundation::CFRetained<CGImage>, String> {
    let area = unsafe { page.boundsForBox(PDFDisplayBox::MediaBox) };
    let k = (dots / 72.0).min(SIDE / area.size.width.max(area.size.height).max(1.0));
    let (w, h) = seen_size(page, area.size);
    let (w, h) = ((w * k) as usize, (h * k) as usize);
    let space = CGColorSpace::new_device_rgb();
    let ctx = unsafe { CGBitmapContextCreate(std::ptr::null_mut(), w, h, 8, 0, space.as_deref(), CGImageAlphaInfo::PremultipliedLast.0) }.ok_or("the page could not be drawn")?;
    CGContext::set_rgb_fill_color(Some(&ctx), 1.0, 1.0, 1.0, 1.0);
    CGContext::fill_rect(Some(&ctx), CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w as f64, height: h as f64 } });
    CGContext::scale_ctm(Some(&ctx), k, k);
    unsafe { page.drawWithBox_toContext(PDFDisplayBox::MediaBox, &ctx) };
    CGBitmapContextCreateImage(Some(&ctx)).ok_or_else(|| "the page could not be drawn".into())
}

/// The text in part of a picture: `area` is x, y (from the top), width and height, each 0 to 1.
/// Comes back in dots of the whole picture, with each long line's slope.
/// What Vision itself is less sure of than `sure` is left out.
fn recognise(image: &CGImage, area: (f64, f64, f64, f64), sure: f32) -> Result<(Vec<Bit>, Vec<f64>), String> {
    let (w, h) = (CGImage::width(Some(image)) as f64, CGImage::height(Some(image)) as f64);
    let (ax, ay, aw, ah) = (area.0 * w, area.1 * h, area.2 * w, area.3 * h);
    let cut = CGImage::with_image_in_rect(Some(image), CGRect { origin: CGPoint { x: ax, y: ay }, size: CGSize { width: aw, height: ah } }).ok_or("the picture could not be read")?;
    let ask = VNRecognizeTextRequest::new();
    ask.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
    ask.setUsesLanguageCorrection(true);
    ask.setRecognitionLanguages(&NSArray::from_retained_slice(&[NSString::from_str("zh-Hans"), NSString::from_str("en-US")]));
    let handler = unsafe { VNImageRequestHandler::initWithCGImage_options(VNImageRequestHandler::alloc(), &cut, &NSDictionary::new()) };
    let one: Retained<VNRequest> = Retained::into_super(Retained::into_super(ask.retain()));
    handler.performRequests_error(&NSArray::from_retained_slice(&[one])).map_err(|e| e.localizedDescription().to_string())?;
    let (mut bits, mut slopes) = (vec![], vec![]);
    for o in ask.results().into_iter().flatten() {
        let Some(best) = o.topCandidates(1).firstObject().filter(|b| b.confidence() >= sure) else { continue };
        let at = |p: CGPoint| (ax + p.x * aw, ay + (1.0 - p.y) * ah);
        let (tl, tr, bl) = unsafe { (at(o.topLeft()), at(o.topRight()), at(o.bottomLeft())) };
        if tr.0 - tl.0 > w * 0.1 {
            slopes.push((tr.1 - tl.1) / (tr.0 - tl.0));
        }
        bits.push(Bit { text: best.string().to_string(), x: tl.0, r: tr.0, y: (tl.1 + bl.1) / 2.0, h: (bl.1 - tl.1).abs().max(1.0) });
    }
    Ok((bits, slopes))
}

/// The text of a picture of a page.
pub fn see(image: &CGImage) -> Result<String, String> {
    let w = CGImage::width(Some(image)) as f64;
    let (mut bits, slopes) = recognise(image, (0.0, 0.0, 1.0, 1.0), 0.0)?;
    let over = 0.05;
    for i in 0..PARTS.0 {
        for j in 0..PARTS.1 {
            let (pw, ph) = (1.0 / PARTS.0 as f64, 1.0 / PARTS.1 as f64);
            let (x0, y0) = ((i as f64 * pw - over).max(0.0), (j as f64 * ph - over).max(0.0));
            let (x1, y1) = (((i + 1) as f64 * pw + over).min(1.0), ((j + 1) as f64 * ph + over).min(1.0));
            for b in recognise(image, (x0, y0, x1 - x0, y1 - y0), 0.4)?.0 {
                // cut through by the part's edge: another part, or the whole, has all of it
                let cut = (x0 > 0.0 && b.x - x0 * w < w * 0.01) || (x1 < 1.0 && x1 * w - b.r < w * 0.01);
                let had = bits.iter().any(|a| (a.y - b.y).abs() < a.h.max(b.h) * 0.6 && a.x < b.r && b.x < a.r);
                if !cut && !had {
                    bits.push(b);
                }
            }
        }
    }
    layout::straighten(&mut bits, slopes);
    Ok(layout::page(bits, w, true))
}

/// A photo or scan kept as a picture, turned the way it was taken.
pub fn photo(bytes: &[u8]) -> Result<Page, String> {
    Ok(Page { label: "picture".into(), text: autoreleasepool(|_| see(&*upright(bytes, SIDE)?))?, seen: true })
}

pub fn photo_picture(bytes: &[u8]) -> Result<Vec<u8>, String> {
    autoreleasepool(|_| jpeg(&*upright(bytes, 1600.0)?))
}

fn upright(bytes: &[u8], side: f64) -> Result<objc2_core_foundation::CFRetained<CGImage>, String> {
    use objc2_core_foundation::{kCFBooleanTrue, CFDictionary, CFNumber, CFRetained, CFType};
    use objc2_image_io::{kCGImageSourceCreateThumbnailFromImageAlways, kCGImageSourceCreateThumbnailWithTransform, kCGImageSourceThumbnailMaxPixelSize, CGImageSource};
    let bad = "the file is damaged, or is not a picture";
    {
        let data = objc2_core_foundation::CFData::from_bytes(bytes);
        unsafe {
            let source = CGImageSource::with_data(&data, None).ok_or(bad)?;
            let yes: &CFType = kCFBooleanTrue.ok_or(bad)?.as_ref();
            let side = CFNumber::new_f64(side);
            let how: CFRetained<CFDictionary<objc2_core_foundation::CFString, CFType>> = CFDictionary::from_slices(
                &[kCGImageSourceCreateThumbnailFromImageAlways, kCGImageSourceCreateThumbnailWithTransform, kCGImageSourceThumbnailMaxPixelSize],
                &[yes, yes, side.as_ref()],
            );
            source.thumbnail_at_index(0, Some(how.as_opaque())).ok_or_else(|| bad.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page of 200 by 400 points with two lines and two columns, written to be read once it is
    /// turned by `turn`.
    fn turned(turn: i64) -> Vec<u8> {
        // where a point of the page as it is seen (from its bottom left) is in the file, and the text's direction
        let at = |x: i64, y: i64| match turn {
            90 => (200 - y, x, "0 1 -1 0"),
            180 => (200 - x, 400 - y, "-1 0 0 -1"),
            270 => (y, 400 - x, "0 -1 1 0"),
            _ => (x, y, "1 0 0 1"),
        };
        let text: String = [("Apples", 20, 150), ("1200", 120, 150), ("Pears", 20, 120), ("3400", 120, 120), ("Oranges here", 20, 90)]
            .iter()
            .map(|(t, x, y)| {
                let (x, y, way) = at(*x, *y);
                format!("BT /F 12 Tf {way} {x} {y} Tm ({t}) Tj ET\n")
            })
            .collect();
        let parts = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 400] /Rotate {turn} /Contents 4 0 R /Resources << /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>"),
            format!("<< /Length {} >>\nstream\n{text}endstream", text.len()),
        ];
        let (mut out, mut places) = (String::from("%PDF-1.4\n"), vec![]);
        for (i, p) in parts.iter().enumerate() {
            places.push(out.len());
            out += &format!("{} 0 obj\n{p}\nendobj\n", i + 1);
        }
        let from = out.len();
        out += &format!("xref\n0 5\n0000000000 65535 f \n{}trailer << /Size 5 /Root 1 0 R >>\nstartxref\n{from}\n%%EOF\n", places.iter().map(|p| format!("{p:010} 00000 n \n")).collect::<String>());
        out.into_bytes()
    }

    #[test]
    fn a_turned_page_is_read_and_drawn_as_it_is_seen() {
        for turn in [0, 90, 180, 270] {
            let pdf = Pdf::open(&turned(turn)).unwrap();
            assert_eq!(pdf.read(0).unwrap().text, "Apples | 1200\nPears | 3400\nOranges here", "turned {turn}");
            let page = unsafe { pdf.0.pageAtIndex(0) }.unwrap();
            let seen = draw(&page, 300.0).unwrap();
            assert_eq!(CGImage::width(Some(&seen)) > CGImage::height(Some(&seen)), turn % 180 != 0);
            let read = see(&seen).unwrap();
            assert!(["Apples", "1200", "Pears", "3400", "Oranges here"].iter().all(|w| read.contains(w)), "turned {turn}: {read}");
        }
    }
}
