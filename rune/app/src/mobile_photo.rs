//! Native photo attachment for the mobile layout (including the desktop preview).

use crate::{app::App, tabs::TabKind, ui::modal::Modal};
use rune::Tx;
use neoism_protocol::agent::{MOBILE_PHOTO_MAX_BYTES, MOBILE_PHOTO_MAX_COUNT};

// Reserve an equal share for each pick so adding another photo never requires
// recompressing an earlier attachment (or changing an existing draft preview).
pub(crate) fn paired_jpeg(name: &str, bytes: &[u8]) -> Option<(String, Vec<u8>)> {
    use image::{ImageDecoder, ImageFormat, ImageReader, codecs::jpeg::JpegEncoder};
    use std::io::Cursor;

    // The paired socket encodes bytes as JSON integers. Aim for at most
    // 1 MiB on the wire per still, even on hosts without a binary codec.
    const SHARE: usize = MOBILE_PHOTO_MAX_BYTES / MOBILE_PHOTO_MAX_COUNT / 4;
    if bytes.len() <= SHARE { return None; }
    const MAX_DECODED: u64 = 160 * 1024 * 1024;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(MAX_DECODED);
    let format = image::guess_format(bytes).ok()?;
    // Never silently turn an animation into its first frame.
    match format {
        ImageFormat::Jpeg | ImageFormat::Bmp => {},
        ImageFormat::Png => {
            let png = image::codecs::png::PngDecoder::with_limits(Cursor::new(bytes), limits.clone()).ok()?;
            if png.is_apng().ok()? { return None; }
        }
        ImageFormat::WebP => {
            if image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)).ok()?.has_animation() { return None; }
        }
        _ => return None,
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    if decoder.total_bytes() > MAX_DECODED { return None; }
    let orientation = decoder.orientation().ok()?;
    let mut photo = image::DynamicImage::from_decoder(decoder).ok()?;
    if photo.width().max(photo.height()) > 2048 { photo = photo.thumbnail(2048, 2048); }
    photo.apply_orientation(orientation);
    if photo.color().has_alpha() {
        let mut rgba = photo.into_rgba8();
        for pixel in rgba.pixels_mut() {
            let a = u16::from(pixel[3]);
            for c in &mut pixel.0[..3] { *c = (255 - (255 - u16::from(*c)) * a / 255) as u8; }
        }
        photo = image::DynamicImage::ImageRgba8(rgba);
    }
    let mut rgb = photo.into_rgb8();
    for (edge, quality) in [(2048, 86), (1600, 78), (1280, 72), (1024, 68), (800, 64), (640, 60), (480, 55)] {
        if rgb.width().max(rgb.height()) > edge {
            rgb = image::DynamicImage::ImageRgb8(rgb).thumbnail(edge, edge).into_rgb8();
        }
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, quality).encode_image(&rgb).ok()?;
        if out.len() <= SHARE {
            let filename = std::path::Path::new(name).with_extension("jpg");
            return Some((filename.to_string_lossy().into_owned(), out));
        }
    }
    None
}

struct Target {
    workspace: String,
    tab: u64,
}

impl Target {
    fn capture(app: &App) -> Option<Self> {
        let tab = app.tabs.get(app.active)?;
        matches!(tab.kind, TabKind::Agent { .. }).then(|| Self {
            workspace: app.workspace_id.clone(),
            tab: tab.id,
        })
    }

    fn apply(self, app: &mut App, attach: impl FnOnce(&mut App)) -> bool {
        let mut applied = false;
        app.with_workspace(&self.workspace, |app| {
            let Some(index) = app.tabs.iter().position(|tab| {
                tab.id == self.tab && matches!(tab.kind, TabKind::Agent { .. })
            }) else { return };
            // The existing attachment APIs operate on active. No selection/focus hooks run.
            let active = std::mem::replace(&mut app.active, index);
            attach(app);
            app.active = active;
            applied = true;
        });
        applied
    }
}

/// Choose one photo for the currently selected agent tab. A sidebar action that opens or
/// selects a chat should do so before calling this function. Cancellation changes nothing.
pub(crate) fn choose(app: &mut App, tx: &mut Tx) {
    let Some(target) = Target::capture(app) else { return };

    #[cfg(not(target_os = "ios"))]
    {
        let options = rune::FileDialogOptions { title: "Choose a photo".into(), ..Default::default() }
            .filter("Images", &["png", "jpg", "jpeg", "webp", "gif", "bmp"]);
        tx.open_file(options, move |app: &mut App, result, _| finish_file(app, target, result));
    }

    #[cfg(target_os = "ios")]
    {
        let _ = tx;
        open_photos(app, ios::Destination::Attachment(target));
    }
}

#[cfg(target_os = "ios")]
pub(crate) fn choose_background(app: &mut App) {
    open_photos(app, ios::Destination::Background);
}

#[cfg(target_os = "ios")]
fn open_photos(app: &mut App, destination: ios::Destination) {
    if app.mobile_photo.is_some() { return; }
    let paired = matches!(destination, ios::Destination::Attachment(_)) && app.paired_chat_device();
    match ios::present(destination, app.waker.clone(), paired) {
        Ok(pending) => app.mobile_photo = Some(pending),
        Err((ios::Destination::Background, error)) => app.mobile_backgrounds.error = Some(error.into()),
        Err((ios::Destination::Attachment(_), error)) => notice(app, error),
    }
}

#[cfg(not(target_os = "ios"))]
fn finish_file(app: &mut App, target: Target, result: rune::FileDialogResult) {
    match result {
        Ok(None) => {},
        Ok(Some(path)) => {
            target.apply(app, |app| {
                use crate::agent::attach::mime_for;
                if path.file_name().and_then(|name| name.to_str()).is_some_and(|name| mime_for(name).starts_with("image/")) {
                    app.attach_images(&[path]);
                } else {
                    notice(app, "Choose a PNG, JPEG, WebP, GIF, or BMP image.");
                }
            });
        }
        Err(error) => { target.apply(app, |app| notice(app, &error.to_string())); }
    }
}

fn notice(app: &mut App, error: &str) {
    app.modal = Some(Modal::notice("Could not attach photo", error));
}

#[cfg(target_os = "ios")]
pub(crate) use ios::{Pending, camera_phone, poll, take_photo};

#[cfg(any(target_os = "ios", test))]
struct Photo {
    name: String,
    bytes: Vec<u8>,
}

#[cfg(any(target_os = "ios", test))]
type Answer = Result<Option<Photo>, &'static str>;

#[cfg(any(target_os = "ios", test))]
fn camera_result(status: i32, load: impl FnOnce() -> Answer) -> Answer {
    match status {
        0 => load(),
        1 => Ok(None),
        2 => Err("Allow camera access for Neoism in Settings to take a photo."),
        3 => Err("Camera access is restricted on this device."),
        4 => Err("The camera is unavailable. Try again or choose an existing photo."),
        _ => Err("Could not convert the captured photo to JPEG."),
    }
}

#[cfg(any(target_os = "ios", test))]
fn finish_attachment(app: &mut App, target: Target, answer: Answer) -> bool {
    match answer {
        Ok(None) => false,
        Ok(Some(photo)) => target.apply(app, |app| {
            app.attach_bytes(&photo.name, crate::agent::attach::mime_for(&photo.name), photo.bytes);
        }),
        Err(error) => target.apply(app, |app| notice(app, error)),
    }
}

#[cfg(target_os = "ios")]
mod ios {
    use super::{Answer, App, Photo, Target, notice};
    use crate::agent::attach::MAX_BYTES;
    use block2::RcBlock;
    use objc2::rc::{Allocated, Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, NSObject};
    use objc2::{ClassType, DeclaredClass, ProtocolType, declare_class, extern_protocol, msg_send, msg_send_id, mutability};
    use objc2_foundation::{NSArray, NSData, NSError, MainThreadMarker, NSObjectProtocol, ns_string};
    use objc2_photos_ui::{PHPickerConfiguration, PHPickerConfigurationAssetRepresentationMode,
        PHPickerFilter, PHPickerResult};
    use objc2_ui_kit::{UIApplication, UIImage, UIImageJPEGRepresentation, UISceneActivationState,
        UIViewController, UIWindowScene};
    use std::cell::RefCell;
    use std::sync::mpsc;

    unsafe extern "C" {
        fn neo_camera_phone() -> bool;
        fn neo_camera_present(root: &UIViewController, reply: &block2::Block<dyn Fn(i32, *mut NSData)>);
    }

    pub(crate) fn camera_phone() -> bool {
        unsafe { neo_camera_phone() }
    }

    pub(crate) fn take_photo(app: &mut App) {
        app.mobile_composer_menu = false;
        if app.mobile_photo.is_some() { return; }
        let Some(target) = Target::capture(app) else { return };
        let Some(root) = MainThreadMarker::new().and_then(presenter) else {
            return notice(app, "There is no active window for the camera.");
        };
        let (sender, receiver) = mpsc::channel();
        let reply = Reply { sender, wake: app.waker.clone(), paired: app.paired_chat_device() };
        let completion = RcBlock::new(move |status: i32, data: *mut NSData| {
            reply.send(super::camera_result(status, || {
                let data = unsafe { data.as_ref() }.ok_or("The camera returned no photo.")?;
                reply.prepare(data, Some("Camera.jpg"))
            }));
        });
        app.mobile_photo = Some(Pending { destination: Destination::Attachment(target), receiver, _delegate: None });
        // UIKit retains the copied block through permission and capture. Only owned
        // bytes cross back from the JPEG worker to the originating window.
        unsafe { neo_camera_present(&root, &completion); }
    }

    pub(super) enum Destination { Attachment(Target), Background }

    struct Reply {
        paired: bool,
        sender: mpsc::Sender<Answer>,
        wake: Option<rune::Waker>,
    }

    impl Reply {
        fn prepare(&self, data: &NSData, name: Option<&str>) -> Answer {
            let mut photo = photo(data, name)?;
            if self.paired {
                if let Some((name, bytes)) = super::paired_jpeg(&photo.name, &photo.bytes) {
                    photo = Photo { name, bytes };
                }
            }
            Ok(Some(photo))
        }

        fn send(&self, answer: Answer) {
            if self.sender.send(answer).is_ok() {
                if let Some(wake) = &self.wake { wake(); }
            }
        }
    }

    pub(crate) struct Pending {
        destination: Destination,
        receiver: mpsc::Receiver<Answer>,
        // PHPicker's delegate property is weak. Keep the delegate alive until the app receives
        // the answer (or drops this window). The delegate never stores App or Tx.
        _delegate: Option<Retained<PickerDelegate>>,
    }

    // The 0.2 bindings only declare the delegate method on macOS. On iOS the first
    // argument is a PHPickerViewController, which is a subclass of UIViewController.
    extern_protocol!(
        unsafe trait PHPickerViewControllerDelegate: NSObjectProtocol {
            #[method(picker:didFinishPicking:)]
            unsafe fn did_finish(&self, picker: &UIViewController, results: &NSArray<PHPickerResult>);
        }

        unsafe impl ProtocolType for dyn PHPickerViewControllerDelegate {}
    );

    declare_class!(
        struct PickerDelegate;

        unsafe impl ClassType for PickerDelegate {
            type Super = NSObject;
            type Mutability = mutability::MainThreadOnly;
            const NAME: &'static str = "NeoismPhotoPickerDelegate";
        }

        impl DeclaredClass for PickerDelegate {
            type Ivars = RefCell<Option<Reply>>;
        }

        unsafe impl NSObjectProtocol for PickerDelegate {}

        unsafe impl PHPickerViewControllerDelegate for PickerDelegate {
            #[method(picker:didFinishPicking:)]
            unsafe fn did_finish(&self, picker: &UIViewController, results: &NSArray<PHPickerResult>) {
                let Some(reply) = self.ivars().borrow_mut().take() else { return };
                // PHPicker does not automatically dismiss, including on Cancel.
                unsafe { picker.dismissViewControllerAnimated_completion(true, None); }
                let Some(result) = (unsafe { results.firstObject() }) else {
                    reply.send(Ok(None));
                    return;
                };
                let provider = unsafe { result.itemProvider() };
                let image_type = ns_string!("public.image");
                if !unsafe { provider.hasItemConformingToTypeIdentifier(image_type) } {
                    reply.send(Err("Photos did not provide an image for this selection."));
                    return;
                }
                let name = unsafe { provider.suggestedName() }.map(|name| name.to_string());
                // The provider copies the block and may call it on a background queue. It
                // captures only Rust-owned, thread-safe data; UIKit presentation stays above.
                let completion = RcBlock::new(move |data: *mut NSData, _: *mut NSError| {
                    let answer = autoreleasepool(|_| {
                        let data = unsafe { data.as_ref() }.ok_or("Could not load this photo from Photos.")?;
                        reply.prepare(data, name.as_deref())
                    });
                    reply.send(answer);
                });
                unsafe { provider.loadDataRepresentationForTypeIdentifier_completionHandler(image_type, &completion); }
            }
        }
    );

    fn photo(data: &NSData, suggested_name: Option<&str>) -> Result<Photo, &'static str> {
        const TOO_LARGE: &str = "Choose a photo smaller than 20 MiB.";
        if data.len() > MAX_BYTES { return Err(TOO_LARGE); }
        if data.is_empty() { return Err("Photos returned an empty image."); }
        // Preserve supported formats (including alpha and animation). Convert other formats
        // that UIKit understands, such as HEIC, to an attachment-compatible JPEG.
        let format = match image::guess_format(data.bytes()) {
            Ok(image::ImageFormat::Png) => Some("png"),
            Ok(image::ImageFormat::Jpeg) => Some("jpg"),
            Ok(image::ImageFormat::Gif) => Some("gif"),
            Ok(image::ImageFormat::WebP) => Some("webp"),
            Ok(image::ImageFormat::Bmp) => Some("bmp"),
            _ => None,
        };
        let (ext, bytes) = if let Some(ext) = format {
            (ext, data.bytes().to_vec())
        } else {
            let image = unsafe { UIImage::imageWithData(data) }.ok_or("Could not decode this photo.")?;
            let jpeg = unsafe { UIImageJPEGRepresentation(&image, 0.9).as_ref() }
                .ok_or("Could not convert this photo to JPEG.")?;
            if jpeg.len() > MAX_BYTES { return Err(TOO_LARGE); }
            ("jpg", jpeg.bytes().to_vec())
        };
        let name = suggested_name.and_then(|name| std::path::Path::new(name).file_stem())
            .and_then(|name| name.to_str()).filter(|name| !name.is_empty()).unwrap_or("Photo");
        Ok(Photo { name: format!("{name}.{ext}"), bytes })
    }

    pub(super) fn present(destination: Destination, wake: Option<rune::Waker>, paired: bool) -> Result<Pending, (Destination, &'static str)> {
        match present_picker(wake, paired) {
            Ok((receiver, delegate)) => Ok(Pending { destination, receiver, _delegate: Some(delegate) }),
            Err(error) => Err((destination, error)),
        }
    }

    fn present_picker(wake: Option<rune::Waker>, paired: bool) -> Result<(mpsc::Receiver<Answer>, Retained<PickerDelegate>), &'static str> {
        let mtm = MainThreadMarker::new().ok_or("Photos must be opened on the UI thread.")?;
        let picker_class = AnyClass::get("PHPickerViewController").ok_or("Photos requires iOS 14 or later.")?;
        let root = presenter(mtm).ok_or("There is no active window for Photos.")?;
        let (sender, receiver) = mpsc::channel();
        // UIKit calls and selector signatures are for PHPicker and UIViewController; the
        // iOS subclass itself is missing from these generated bindings.
        unsafe {
            if root.presentedViewController().is_some() {
                return Err("Close the current system dialog before opening Photos.");
            }
            let configuration = PHPickerConfiguration::new();
            configuration.setFilter(Some(&PHPickerFilter::imagesFilter()));
            configuration.setSelectionLimit(1);
            configuration.setPreferredAssetRepresentationMode(PHPickerConfigurationAssetRepresentationMode::Compatible);
            let picker: Allocated<UIViewController> = msg_send_id![picker_class, alloc];
            let picker: Retained<UIViewController> = msg_send_id![picker, initWithConfiguration: &*configuration];
            let delegate = mtm.alloc::<PickerDelegate>().set_ivars(RefCell::new(Some(Reply { sender, wake, paired })));
            let delegate: Retained<PickerDelegate> = msg_send_id![super(delegate), init];
            let _: () = msg_send![&*picker, setDelegate: &*delegate];
            // Use the picker's own Cancel button so every dismissal reports a result.
            picker.setModalInPresentation(true);
            root.presentViewController_animated_completion(&picker, true, None);
            Ok((receiver, delegate))
        }
    }

    fn presenter(mtm: MainThreadMarker) -> Option<Retained<UIViewController>> {
        let application = UIApplication::sharedApplication(mtm);
        for scene in unsafe { application.connectedScenes() }.iter() {
            if !scene.is_kind_of::<UIWindowScene>() || unsafe { scene.activationState() } != UISceneActivationState::ForegroundActive {
                continue;
            }
            // The class check above establishes that this is a window scene.
            let scene = unsafe { Retained::cast::<UIWindowScene>(scene.retain()) };
            for window in unsafe { scene.windows() }.iter() {
                if window.isKeyWindow() { return window.rootViewController(); }
            }
        }
        None
    }

    pub(crate) fn poll(app: &mut App) -> bool {
        let Some(pending) = &app.mobile_photo else { return false };
        let answer = match pending.receiver.try_recv() {
            Ok(answer) => answer,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err("Photos closed without returning an image."),
        };
        let Some(pending) = app.mobile_photo.take() else { return false };
        match (pending.destination, answer) {
            (_, Ok(None)) => false,
            (Destination::Attachment(target), answer) => super::finish_attachment(app, target, answer),
            (Destination::Background, Ok(Some(photo))) => {
                app.import_background_photo(photo.name, photo.bytes);
                true
            }
            (Destination::Background, Err(error)) => {
                app.mobile_backgrounds.error = Some(error.into());
                true
            }
        }
    }
}

#[cfg(all(test, not(target_os = "ios")))]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn paired_camera_jpeg_fits_one_slot_without_recompressing_small_photos() {
        let mut seed = 42u32;
        let pixels = image::RgbImage::from_fn(1800, 1200, |_, _| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let [_, r, g, b] = seed.to_le_bytes();
            image::Rgb([r, g, b])
        });
        let mut original = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut original, 100).encode_image(&pixels).unwrap();
        assert!(original.len() > MOBILE_PHOTO_MAX_BYTES);
        let (name, bytes) = paired_jpeg("IMG_001.JPG", &original).unwrap();
        assert_eq!(name, "IMG_001.jpg");
        assert!(serde_json::to_vec(&bytes).unwrap().len() <= 1024 * 1024 + 1);
        let photo = image::load_from_memory(&bytes).unwrap();
        assert!((photo.width() * 2).abs_diff(photo.height() * 3) <= 3);
        assert!(paired_jpeg(&name, &bytes).is_none());
    }

    fn chat(app: &mut App) -> Target {
        app.open_tab(TabKind::Agent { session: None });
        Target::capture(app).unwrap()
    }

    #[test]
    fn camera_appends_only_to_the_original_neo_or_regular_draft() {
        for agent in ["neo", "regular"] {
            let mut app = App::new();
            app.load_fixture("origin", "Chat", "[]");
            app.sessions.get_mut("origin").unwrap().selection.get_or_insert_with(Default::default).agent = agent.into();
            assert_eq!(app.is_neo_session("origin"), agent == "neo");
            let target = Target::capture(&app).unwrap();
            let id = target.tab;
            app.tabs[app.active].draft.paste("keep this ");
            assert!(app.attach_bytes("first.png", "image/png", vec![1]));
            let before = app.active_tab().draft.text.clone();
            let visible = chat(&mut app).tab;
            let answer = camera_result(0, || Ok(Some(Photo { name: "Camera.jpg".into(), bytes: vec![2] })));
            assert!(finish_attachment(&mut app, target, answer));
            assert_eq!(app.active_tab().id, visible);
            assert!(app.active_tab().draft.text.is_empty());
            let origin = app.tabs.iter().find(|t| t.id == id).unwrap();
            assert!(matches!(&origin.kind, TabKind::Agent { session: Some(s) } if s == "origin"));
            assert!(origin.draft.text.starts_with(&before));
            assert!(origin.draft.text.contains("[image2]"));
            assert_eq!(app.attach.pending[&id].len(), 2);
            assert_eq!(app.attach.pending[&id][0].name, "first.png");
            assert_eq!(app.attach.pending[&id][1].mime, "image/jpeg");
        }
    }

    #[test]
    fn camera_cancel_is_silent_and_failures_leave_draft_intact() {
        let mut app = App::new();
        let id = chat(&mut app).tab;
        assert!(app.attach_bytes("first.png", "image/png", vec![1]));
        let before = app.active_tab().draft.text.clone();
        for (status, hint) in [(1, None), (2, Some("Settings")), (3, Some("restricted")), (4, Some("unavailable")), (5, Some("JPEG"))] {
            let target = Target::capture(&app).unwrap();
            let answer = camera_result(status, || panic!("no image to load"));
            if let Some(hint) = hint { assert!(answer.as_ref().err().unwrap().contains(hint)); }
            finish_attachment(&mut app, target, answer);
            assert_eq!(app.modal.take().is_some(), hint.is_some());
            assert_eq!(app.active_tab().draft.text, before);
            assert_eq!(app.attach.pending[&id].len(), 1);
        }
    }

    #[test]
    fn file_dialog_attaches_to_the_originating_tab_in_a_parked_workspace() {
        let mut app = App::new();
        let target = chat(&mut app);
        let origin = target.tab;
        let next_tab = chat(&mut app).tab;
        app.new_workspace();
        let visible = chat(&mut app).tab;

        let mut image = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
        image.write_all(b"photo bytes").unwrap();
        finish_file(&mut app, target, Ok(Some(image.path().to_owned())));

        assert_eq!(app.workspace_active, 1);
        assert_eq!(app.active_tab().id, visible);
        assert!(app.active_tab().draft.text.is_empty());
        assert!(!app.attach.pending.contains_key(&origin), "parked attachments stay with their workspace");
        app.select_workspace(0);
        assert_eq!(app.attach.pending[&origin][0].mime, "image/png");
        assert_eq!(app.active_tab().id, next_tab);
        assert!(app.active_tab().draft.text.is_empty());
        assert!(app.tabs.iter().find(|tab| tab.id == origin).unwrap().draft.text.contains("[image1]"));
    }

    #[test]
    fn cancellation_and_closed_tabs_do_not_affect_another_draft() {
        let mut app = App::new();
        let target = chat(&mut app);
        finish_file(&mut app, target, Ok(None));
        assert!(app.modal.is_none());
        assert!(app.active_tab().draft.text.is_empty());

        let target = Target::capture(&app).unwrap();
        app.close_tab_now(app.active);
        chat(&mut app);
        finish_file(&mut app, target, Ok(Some("missing.jpg".into())));
        assert!(app.modal.is_none());
        assert!(app.attach.pending.is_empty());
        assert!(app.active_tab().draft.text.is_empty());
    }
}