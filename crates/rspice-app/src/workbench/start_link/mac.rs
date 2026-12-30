//! Links on macOS, which reach RSpice as an event whether it runs or is just
//! being started, and never as an argument.

use std::sync::{Mutex, PoisonError};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{AnyThread, define_class, msg_send, sel};
use objc2_app_kit::NSApplicationWillFinishLaunchingNotification;
use objc2_foundation::{NSAppleEventDescriptor, NSNotification, NSNotificationCenter};

type Take = Box<dyn Fn(String) + Send>;

/// The link that came before there was a window, and what takes the ones that
/// come after.
static LINKS: Mutex<(Option<String>, Option<Take>)> = Mutex::new((None, None));

/// "GURL", the class and the kind of the event that brings a link.
const GET_URL: u32 = u32::from_be_bytes(*b"GURL");
/// "----", what an event is about.
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

define_class!(
    // SAFETY: the class keeps nothing and has no drop of its own.
    #[unsafe(super(NSObject))]
    #[name = "RSpiceLinks"]
    struct LinkHandler;

    impl LinkHandler {
        #[unsafe(method(willFinishLaunching:))]
        fn will_finish_launching(&self, _: &NSNotification) {
            let target: &AnyObject = self;
            // SAFETY: the selector is this class's own and takes the two
            // descriptors that the manager passes. The object is never freed.
            unsafe {
                let manager: *mut AnyObject =
                    msg_send![objc2::class!(NSAppleEventManager), sharedAppleEventManager];
                let _: () = msg_send![
                    manager,
                    setEventHandler: target,
                    andSelector: sel!(openLink:withReply:),
                    forEventClass: GET_URL,
                    andEventID: GET_URL
                ];
            }
        }

        #[unsafe(method(openLink:withReply:))]
        fn open_link(&self, event: &NSAppleEventDescriptor, _: &NSAppleEventDescriptor) {
            // SAFETY: the event answers with a descriptor of its own, or none.
            let link: Option<Retained<NSAppleEventDescriptor>> =
                unsafe { msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT] };
            if let Some(link) = link.and_then(|link| link.stringValue()) {
                put(link.to_string());
            }
        }
    }
);

fn put(link: String) {
    let mut links = LINKS.lock().unwrap_or_else(PoisonError::into_inner);
    match &links.1 {
        Some(take) => take(link),
        None => links.0 = Some(link),
    }
}

/// Listen for links. Called before the application is created, because the
/// one that started it comes while it is being launched.
pub fn listen() {
    // SAFETY: plain creation of an object that keeps nothing.
    let handler: Retained<LinkHandler> = unsafe { msg_send![LinkHandler::alloc(), init] };
    // SAFETY: the selector is the class's own and takes a notification. The
    // center does not hold the object, so it is never freed.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &handler,
            sel!(willFinishLaunching:),
            Some(NSApplicationWillFinishLaunchingNotification),
            None,
        );
    }
    std::mem::forget(handler);
}

/// Give every link to `take`, the one that came already first.
pub fn give_to(take: impl Fn(String) + Send + 'static) {
    let mut links = LINKS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(link) = links.0.take() {
        take(link);
    }
    links.1 = Some(Box::new(take));
}
