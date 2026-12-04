//! Discovery and extraction of image objects on PDF pages.
//!
//! Images are visited in content-stream order, descending into Form XObjects
//! (a common wrapper for figures and scanned pages). Each image is decoded with
//! its mask and colour space applied (`get_processed_image`), falling back to
//! the raw bitmap when PDFium cannot render it.

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::ops::ControlFlow;
use std::path::Path;

use pdfium_render::prelude::{
    PdfDocument, PdfPage, PdfPageImageObject, PdfPageObject, PdfPageObjectsCommon,
};

use crate::error::display_path;
use crate::imaging::{self, Encoded, OutputFormat};

use super::types::{
    ExtractedImage, ImageOutcome, ImagePayload, ImageStop, ImageTarget, MAX_IMAGE_PIXELS,
};

/// Deepest Form XObject nesting that is searched for images.
const MAX_FORM_DEPTH: usize = 8;

/// Visits every image object on `page` in content order.
fn for_each_image(
    page: &PdfPage<'_>,
    visit: &mut dyn FnMut(&PdfPageImageObject<'_>) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let objects = page.objects();
    for index in 0..objects.len() {
        if let Ok(object) = objects.get(index) {
            walk(&object, 0, visit)?;
        }
    }
    ControlFlow::Continue(())
}

fn walk(
    object: &PdfPageObject<'_>,
    depth: usize,
    visit: &mut dyn FnMut(&PdfPageImageObject<'_>) -> ControlFlow<()>,
) -> ControlFlow<()> {
    if let Some(image) = object.as_image_object() {
        return visit(image);
    }
    if depth < MAX_FORM_DEPTH
        && let Some(form) = object.as_x_object_form_object()
    {
        for index in 0..form.len() {
            if let Ok(child) = form.get(index) {
                walk(&child, depth + 1, visit)?;
            }
        }
    }
    ControlFlow::Continue(())
}

/// Native pixel size of an image object, when PDFium can report it.
fn pixel_size(image: &PdfPageImageObject<'_>) -> Option<(u32, u32)> {
    let width = u32::try_from(image.width().ok()?).ok()?;
    let height = u32::try_from(image.height().ok()?).ok()?;
    Some((width, height))
}

/// Counts images at least `min_side` pixels on both sides.
pub fn count_images(page: &PdfPage<'_>, min_side: u32) -> usize {
    let mut count = 0;
    let _ = for_each_image(page, &mut |image| {
        if pixel_size(image).is_some_and(|(w, h)| w >= min_side && h >= min_side) {
            count += 1;
        }
        ControlFlow::Continue(())
    });
    count
}

/// Per-call extraction settings and accumulated results.
pub struct Collector<'r> {
    /// Maximum images to return or save.
    pub max_images: usize,
    /// Skip images smaller than this on either side.
    pub min_side: u32,
    /// Output encoding.
    pub format: OutputFormat,
    /// Inline response or directory.
    pub target: &'r ImageTarget,
    /// File-name prefix for saved images.
    pub stem: String,
    /// Results so far.
    pub outcome: ImageOutcome,
    seen: HashSet<u64>,
    inline_bytes: usize,
}

impl<'r> Collector<'r> {
    /// Creates a collector for one tool call. Images whose fingerprint is in
    /// `known` were returned earlier in the call and count as duplicates.
    pub fn new(
        max_images: usize,
        min_side: u32,
        format: OutputFormat,
        target: &'r ImageTarget,
        stem: String,
        known: HashSet<u64>,
    ) -> Self {
        Self {
            max_images,
            min_side,
            format,
            target,
            stem,
            outcome: ImageOutcome::default(),
            seen: known,
            inline_bytes: 0,
        }
    }

    /// Ends collection, returning the results with every fingerprint seen.
    pub fn finish(self) -> ImageOutcome {
        let mut outcome = self.outcome;
        outcome.known_images = self.seen;
        outcome
    }

    /// Extracts the images of one page. Returns `Break` when extraction must stop.
    pub fn visit_page(
        &mut self,
        doc: &PdfDocument<'_>,
        page: &PdfPage<'_>,
        page_number: usize,
    ) -> ControlFlow<()> {
        self.outcome.scanned_pages += 1;
        let mut index_on_page = 0usize;
        for_each_image(page, &mut |image| {
            index_on_page += 1;
            self.visit_image(doc, image, page_number, index_on_page)
        })
    }

    fn visit_image(
        &mut self,
        doc: &PdfDocument<'_>,
        image: &PdfPageImageObject<'_>,
        page_number: usize,
        index_on_page: usize,
    ) -> ControlFlow<()> {
        let label = format!("page {page_number} image #{index_on_page}");
        let Some((width, height)) = pixel_size(image) else {
            self.outcome
                .failures
                .push(format!("{label}: PDFium could not report its pixel size"));
            return ControlFlow::Continue(());
        };
        if width < self.min_side || height < self.min_side {
            self.outcome.skipped_small += 1;
            return ControlFlow::Continue(());
        }
        if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
            self.outcome.skipped_oversized += 1;
            return ControlFlow::Continue(());
        }
        if self.outcome.images.len() >= self.max_images {
            self.outcome.stop = Some((ImageStop::Limit, page_number, index_on_page));
            return ControlFlow::Break(());
        }

        let decoded = match decode(doc, image, width, height) {
            Ok(decoded) => decoded,
            Err(err) => {
                self.outcome
                    .failures
                    .push(format!("{label}: decoding failed ({err})"));
                return ControlFlow::Continue(());
            }
        };
        // Report the size actually extracted, so captions only say "shown at"
        // when this tool scaled the image.
        let (width, height) = (decoded.width(), decoded.height());

        let mut hasher = DefaultHasher::new();
        (decoded.width(), decoded.height()).hash(&mut hasher);
        decoded.as_bytes().hash(&mut hasher);
        if !self.seen.insert(hasher.finish()) {
            self.outcome.skipped_duplicate += 1;
            return ControlFlow::Continue(());
        }

        let target = self.target;
        let payload = match target {
            ImageTarget::Inline {
                max_dimension,
                budget_bytes,
            } => {
                let encoded = match imaging::encode(&decoded, Some(*max_dimension), self.format) {
                    Ok(encoded) => encoded,
                    Err(err) => {
                        self.outcome.failures.push(format!("{label}: {err}"));
                        return ControlFlow::Continue(());
                    }
                };
                if self.inline_bytes + encoded.bytes.len() > *budget_bytes {
                    self.outcome.stop = Some((ImageStop::Budget, page_number, index_on_page));
                    return ControlFlow::Break(());
                }
                self.inline_bytes += encoded.bytes.len();
                ImagePayload::Inline(encoded)
            }
            ImageTarget::Directory { dir, overwrite } => {
                let encoded = match imaging::encode(&decoded, None, self.format) {
                    Ok(encoded) => encoded,
                    Err(err) => {
                        self.outcome.failures.push(format!("{label}: {err}"));
                        return ControlFlow::Continue(());
                    }
                };
                let name = format!(
                    "{}-p{page_number:04}-{index_on_page:02}.{}",
                    self.stem, encoded.extension
                );
                match write_image(&dir.join(name), &encoded, *overwrite) {
                    Ok(payload) => payload,
                    Err(err) => {
                        self.outcome.failures.push(format!("{label}: {err}"));
                        return ControlFlow::Continue(());
                    }
                }
            }
        };

        self.outcome.images.push(ExtractedImage {
            page_number,
            index_on_page,
            source_width: width,
            source_height: height,
            payload,
        });
        ControlFlow::Continue(())
    }
}

/// Decodes an image object at its native resolution.
///
/// The processed image applies soft masks, stencil masks and colour spaces,
/// but PDFium renders it through the object's matrix and the result is often
/// a few pixels off the native size. The raw bitmap is pixel-exact but ignores
/// masks, so it is used only when the processed image is fully opaque.
fn decode(
    doc: &PdfDocument<'_>,
    image: &PdfPageImageObject<'_>,
    width: u32,
    height: u32,
) -> Result<image::DynamicImage, pdfium_render::prelude::PdfiumError> {
    let processed = match image.get_processed_image(doc) {
        Ok(processed) => processed,
        Err(_) => return image.get_raw_image(),
    };
    if (processed.width(), processed.height()) == (width, height)
        || imaging::has_transparency(&processed)
    {
        return Ok(processed);
    }
    match image.get_raw_image() {
        Ok(raw) if (raw.width(), raw.height()) == (width, height) => Ok(raw),
        _ => Ok(processed),
    }
}

fn write_image(path: &Path, encoded: &Encoded, overwrite: bool) -> Result<ImagePayload, String> {
    let mut options = OpenOptions::new();
    options.write(true);
    if overwrite {
        options.create(true).truncate(true);
    } else {
        options.create_new(true);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            return Ok(ImagePayload::AlreadyExists {
                path: display_path(path),
            });
        }
        Err(err) => return Err(format!("cannot create '{}': {err}", display_path(path))),
    };
    file.write_all(&encoded.bytes)
        .map_err(|err| format!("cannot write '{}': {err}", display_path(path)))?;
    Ok(ImagePayload::Saved {
        path: display_path(path),
        width: encoded.width,
        height: encoded.height,
        bytes: encoded.bytes.len() as u64,
        format: if encoded.mime == "image/png" {
            "PNG"
        } else {
            "JPEG"
        },
    })
}
