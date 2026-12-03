use super::{Backend, check_deadline};
use objc2::{AnyThread, rc::autoreleasepool};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSString};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRequest, VNRequestTextRecognitionLevel,
};
use std::{io, sync::atomic::AtomicBool, time::Instant};

pub(super) const BACKEND: Backend = Backend::Vision;

pub(super) fn available() -> io::Result<Vec<String>> {
    autoreleasepool(|_| {
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        // The text recognition request supports this instance method on macOS 15.
        let languages = unsafe { request.supportedRecognitionLanguagesAndReturnError() }
            .map_err(|error| io::Error::other(error.localizedDescription().to_string()))?;
        Ok((0..languages.count())
            .map(|index| languages.objectAtIndex(index).to_string())
            .collect())
    })
}

pub(super) fn recognize(
    bytes: &[u8],
    _: image::ImageFormat,
    selected: &[String],
    cancelled: &AtomicBool,
    deadline: Instant,
) -> io::Result<String> {
    autoreleasepool(|_| {
        check_deadline(cancelled, deadline)?;
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        request.setUsesLanguageCorrection(true);
        let languages = selected
            .iter()
            .map(|tag| NSString::from_str(tag))
            .collect::<Vec<_>>();
        request.setRecognitionLanguages(&NSArray::from_retained_slice(&languages));
        let source = NSData::with_bytes(bytes);
        let handler = VNImageRequestHandler::initWithData_options(
            VNImageRequestHandler::alloc(),
            &source,
            &NSDictionary::new(),
        );
        handler
            .performRequests_error(&NSArray::from_slice(&[&request as &VNRequest]))
            .map_err(|error| io::Error::other(error.localizedDescription().to_string()))?;
        check_deadline(cancelled, deadline)?;
        let mut text = String::new();
        if let Some(results) = request.results() {
            for index in 0..results.count() {
                if let Some(wording) = results.objectAtIndex(index).topCandidates(1).firstObject() {
                    super::push_line(&mut text, &wording.string().to_string())?;
                }
            }
        }
        Ok(text)
    })
}
