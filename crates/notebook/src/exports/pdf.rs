use super::{ExportDocument, PaperSize, check_cancelled};
use genpdf::{
    Document, Element, PaperSize as PdfPaperSize, SimplePageDecorator,
    elements::Paragraph,
    fonts,
    style::{Effect, Style},
};
use std::{
    fs::File,
    io::{self, Write},
    sync::atomic::{AtomicBool, Ordering},
};

const REGULAR: &[u8] = include_bytes!("../../../../assets/fonts/DejaVuSans.ttf");
const BOLD: &[u8] = include_bytes!("../../../../assets/fonts/DejaVuSans-Bold.ttf");

pub(super) fn write_pdf(
    file: &mut File,
    source: &ExportDocument,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    let regular = fonts::FontData::new(REGULAR.to_vec(), None)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let bold = fonts::FontData::new(BOLD.to_vec(), None)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let family = fonts::FontFamily {
        regular: regular.clone(),
        bold: bold.clone(),
        italic: regular,
        bold_italic: bold,
    };

    let mut document = Document::new(family);
    document.set_title(&source.title);
    document.set_font_size(10);
    document.set_line_spacing(1.15);
    document.set_paper_size(match source.paper {
        PaperSize::A4 => PdfPaperSize::A4,
        PaperSize::Letter => PdfPaperSize::Letter,
    });
    let running_head = source.running_head.clone();
    let mut decorator = SimplePageDecorator::new();
    decorator.set_margins(18);
    decorator.set_header(move |page| {
        Paragraph::new(format!("{running_head} · {page}")).styled(Style::new().with_font_size(8))
    });
    document.set_page_decorator(decorator);

    push_paragraph(
        &mut document,
        Paragraph::new(source.title.clone()).styled(Style::new().bold().with_font_size(17)),
        cancelled,
    )?;
    for metadata in &source.metadata {
        push_paragraph(&mut document, Paragraph::new(metadata), cancelled)?;
    }
    if let Some(banner) = &source.banner {
        push_paragraph(
            &mut document,
            Paragraph::new(banner).styled(Effect::Bold),
            cancelled,
        )?;
    }
    if !source.summary.is_empty() {
        push_paragraph(
            &mut document,
            Paragraph::new("Assistant summary").styled(Style::new().bold().with_font_size(13)),
            cancelled,
        )?;
        for line in &source.summary {
            push_paragraph(&mut document, Paragraph::new(line), cancelled)?;
        }
    }
    if !source.disclaimer.is_empty() {
        push_paragraph(
            &mut document,
            Paragraph::new(source.disclaimer.clone())
                .styled(Style::new().italic().with_font_size(9)),
            cancelled,
        )?;
    }
    for paragraph in &source.paragraphs {
        push_paragraph(&mut document, Paragraph::new(paragraph), cancelled)?;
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
        push_paragraph(&mut document, Paragraph::new(text), cancelled)?;
    }

    check_cancelled(cancelled)?;
    let result = document.render(CancelWriter { file, cancelled });
    check_cancelled(cancelled)?;
    result.map_err(|error| io::Error::other(error.to_string()))?;
    check_cancelled(cancelled)
}

fn push_paragraph(
    document: &mut Document,
    paragraph: impl Element + 'static,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    document.push(paragraph);
    Ok(())
}

struct CancelWriter<'a> {
    file: &'a mut File,
    cancelled: &'a AtomicBool,
}

impl Write for CancelWriter<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Export cancelled.",
            ));
        }
        self.file.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Export cancelled.",
            ));
        }
        self.file.flush()
    }
}
