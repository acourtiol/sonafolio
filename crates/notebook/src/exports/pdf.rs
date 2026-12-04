use super::{ExportDocument, PaperSize, check_cancelled};
use krilla::{
    Document,
    geom::Point,
    metadata::Metadata,
    page::PageSettings,
    surface::Surface,
    text::{Font, TextDirection},
};
use rustybuzz::{Face, UnicodeBuffer};
use std::{
    fs::File,
    io::{self, Write},
    sync::atomic::AtomicBool,
};
use unicode_linebreak::linebreaks;
use unicode_segmentation::UnicodeSegmentation;

const REGULAR: &[u8] = include_bytes!("../../../../assets/fonts/DejaVuSans.ttf");
const BOLD: &[u8] = include_bytes!("../../../../assets/fonts/DejaVuSans-Bold.ttf");
const MARGIN: f32 = 51.02;

struct TextFont {
    pdf: Font,
    metrics: Face<'static>,
}

impl TextFont {
    fn new(bytes: &'static [u8]) -> io::Result<Self> {
        let invalid_font = || io::Error::other("Could not load the bundled PDF typeface.");
        Ok(Self {
            pdf: Font::new(bytes.to_vec().into(), 0).ok_or_else(invalid_font)?,
            metrics: Face::from_slice(bytes, 0).ok_or_else(invalid_font)?,
        })
    }

    fn width(&self, text: &str, size: f32) -> f32 {
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        let glyphs = rustybuzz::shape(&self.metrics, &[], buffer);
        let advance: f32 = glyphs
            .glyph_positions()
            .iter()
            .map(|glyph| glyph.x_advance as f32)
            .sum();
        advance.abs() * size / self.metrics.units_per_em() as f32
    }

    fn wrap<'a>(&self, text: &'a str, size: f32, width: f32) -> Vec<&'a str> {
        let mut lines = Vec::new();
        let mut start = 0;
        let mut previous_break = 0;
        for (end, _) in linebreaks(text) {
            while self.width(text[start..end].trim(), size) > width {
                let split = if previous_break > start {
                    previous_break
                } else {
                    // A long URL or word still needs to fit on the page.
                    let mut boundaries = text[start..end]
                        .grapheme_indices(true)
                        .skip(1)
                        .map(|(offset, _)| start + offset)
                        .chain(std::iter::once(end));
                    let first = boundaries.next().expect("nonempty overwide text");
                    boundaries
                        .take_while(|&boundary| {
                            self.width(text[start..boundary].trim(), size) <= width
                        })
                        .last()
                        .unwrap_or(first)
                };
                lines.push(text[start..split].trim());
                start = split;
            }
            previous_break = end;
        }
        if start < text.len() || lines.is_empty() {
            lines.push(text[start..].trim());
        }
        lines
    }

    fn draw(&self, surface: &mut Surface<'_>, x: f32, y: f32, text: &str, size: f32) {
        if !text.is_empty() {
            surface.draw_text(
                Point::from_xy(x, y),
                self.pdf.clone(),
                size,
                text,
                false,
                TextDirection::Auto,
            );
        }
    }
}

struct Line {
    text: String,
    font: Font,
    size: f32,
}

pub(super) fn write_pdf(
    file: &mut File,
    source: &ExportDocument,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    let regular = TextFont::new(REGULAR)?;
    let bold = TextFont::new(BOLD)?;
    let (width, height) = match source.paper {
        PaperSize::A4 => (595.28, 841.89),
        PaperSize::Letter => (612.0, 792.0),
    };
    let body_width = width - 2.0 * MARGIN;
    let mut lines = Vec::new();
    let mut append = |text: &str, font: &TextFont, size| {
        check_cancelled(cancelled)?;
        for paragraph in text.split('\n') {
            lines.extend(
                font.wrap(paragraph, size, body_width)
                    .into_iter()
                    .map(|text| Line {
                        text: text.to_owned(),
                        font: font.pdf.clone(),
                        size,
                    }),
            );
        }
        Ok::<(), io::Error>(())
    };

    append(&source.title, &bold, 17.0)?;
    for metadata in &source.metadata {
        append(metadata, &regular, 10.0)?;
    }
    if let Some(banner) = &source.banner {
        append(banner, &bold, 10.0)?;
    }
    if !source.summary.is_empty() {
        append("Assistant summary", &bold, 13.0)?;
        for line in &source.summary {
            append(line, &regular, 10.0)?;
        }
    }
    if !source.disclaimer.is_empty() {
        append(&source.disclaimer, &regular, 9.0)?;
    }
    for paragraph in &source.paragraphs {
        append(paragraph, &regular, 10.0)?;
    }
    for entry in &source.lines {
        let stamp = entry
            .stamp
            .as_ref()
            .map_or_else(String::new, |value| format!("[{value}] "));
        let text = if let Some(speaker) = &entry.speaker {
            let suffix = if entry.continued { " (cont'd): " } else { ": " };
            format!("{stamp}{speaker}{suffix}{}", entry.text)
        } else {
            format!("{stamp}{}", entry.text)
        };
        append(&text, &regular, 10.0)?;
    }

    let mut document = Document::new();
    document.set_metadata(Metadata::new().title(source.title.clone()));
    let mut lines = lines.into_iter().peekable();
    let mut page_number = 0;
    while lines.peek().is_some() {
        check_cancelled(cancelled)?;
        page_number += 1;
        let mut page = document.start_page_with(
            PageSettings::from_wh(width, height).expect("positive paper dimensions"),
        );
        let mut surface = page.surface();
        let page_label = page_number.to_string();
        regular.draw(
            &mut surface,
            width - MARGIN - regular.width(&page_label, 8.0),
            MARGIN,
            &page_label,
            8.0,
        );
        let mut y = MARGIN;
        for header in regular
            .wrap(&source.running_head, 8.0, body_width - 35.0)
            .into_iter()
            .take(3)
        {
            regular.draw(&mut surface, MARGIN, y, header, 8.0);
            y += 10.0;
        }
        y += 5.0;
        while let Some(line) = lines.next_if(|line| y + line.size <= height - MARGIN) {
            check_cancelled(cancelled)?;
            y += line.size;
            if !line.text.is_empty() {
                surface.draw_text(
                    Point::from_xy(MARGIN, y),
                    line.font,
                    line.size,
                    &line.text,
                    false,
                    TextDirection::Auto,
                );
            }
            y += 0.15 * line.size;
        }
        surface.finish();
        page.finish();
    }

    let pdf = document
        .finish()
        .map_err(|error| io::Error::other(format!("{error:?}")))?;
    for bytes in pdf.chunks(64 * 1024) {
        check_cancelled(cancelled)?;
        file.write_all(bytes)?;
    }
    check_cancelled(cancelled)
}
