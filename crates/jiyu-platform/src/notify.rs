//! Desktop notifications whose click copies text to the clipboard
//! (requirements: URL の受け取り方; ADR 0019).
//!
//! On macOS they go through `UNUserNotificationCenter`, which only works in a
//! process started from jiyu's app bundle: anywhere else it aborts the
//! process. Every entry point checks [`available`] first.

use std::io;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    NotDetermined,
    Denied,
    Allowed,
}

#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(not(target_os = "macos"))]
pub use other::*;

#[cfg(target_os = "macos")]
mod macos {
    use std::ptr::NonNull;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;

    use block2::{DynBlock, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, ProtocolObject};
    use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
    use objc2_foundation::{NSBundle, NSDictionary, NSError, NSObject, NSObjectProtocol, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
        UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions, UNNotificationRequest,
        UNNotificationResponse, UNNotificationSettings, UNUserNotificationCenter,
        UNUserNotificationCenterDelegate,
    };

    use super::{Duration, Permission, io};

    const QUERY_TIMEOUT: Duration = Duration::from_secs(10);

    const COPY_KEY: &str = "copy";

    /// Whether this process runs from jiyu's app bundle, where the
    /// notification center can be used.
    pub fn available() -> bool {
        NSBundle::mainBundle()
            .bundleIdentifier()
            .is_some_and(|id| id.to_string() == crate::bundle::IDENTIFIER)
    }

    fn center() -> io::Result<Retained<UNUserNotificationCenter>> {
        if !available() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "notifications need jiyu to run from its app bundle",
            ));
        }
        Ok(UNUserNotificationCenter::currentNotificationCenter())
    }

    pub fn permission() -> io::Result<Permission> {
        let center = center()?;
        let (tx, rx) = mpsc::channel();
        let handler = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
            // SAFETY: the notification center passes valid settings.
            let status = unsafe { settings.as_ref() }.authorizationStatus();
            let _ = tx.send(status);
        });
        center.getNotificationSettingsWithCompletionHandler(&handler);
        let status = rx
            .recv_timeout(QUERY_TIMEOUT)
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the notification center did not answer"))?;
        Ok(match status {
            UNAuthorizationStatus::NotDetermined => Permission::NotDetermined,
            UNAuthorizationStatus::Denied => Permission::Denied,
            // Provisional and ephemeral permissions also deliver.
            _ => Permission::Allowed,
        })
    }

    /// Asks the user to allow notifications. macOS asks only once; after
    /// that it answers with the user's earlier choice.
    ///
    /// Returns `None` if the user has not answered within `wait`.
    pub fn request_permission(wait: Duration) -> io::Result<Option<bool>> {
        let center = center()?;
        let (tx, rx) = mpsc::channel();
        let handler = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            let result = if error.is_null() {
                Ok(granted.as_bool())
            } else {
                // SAFETY: a non-null error is a valid NSError.
                Err(unsafe { &*error }.localizedDescription().to_string())
            };
            let _ = tx.send(result);
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &handler,
        );
        match rx.recv_timeout(wait) {
            Ok(Ok(granted)) => Ok(Some(granted)),
            Ok(Err(err)) => Err(io::Error::other(err)),
            Err(_) => Ok(None),
        }
    }

    /// Posts a notification. Clicking it copies `copy` to the clipboard,
    /// once [`handle_clicks`] has been called in this process.
    pub fn send(title: &str, body: &str, copy: &str) -> io::Result<()> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);

        let center = center()?;
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        let key = NSString::from_str(COPY_KEY);
        let value = NSString::from_str(copy);
        let user_info = NSDictionary::<NSString, NSString>::from_slices(&[&*key], &[&*value]);
        // SAFETY: an NSDictionary of strings is an NSDictionary of objects,
        // and strings are property-list values, as userInfo requires.
        unsafe { content.setUserInfo(&Retained::cast_unchecked::<NSDictionary>(user_info)) };

        let id = format!(
            "jiyu-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&id),
            &content,
            None,
        );
        let (tx, rx) = mpsc::channel();
        let handler = RcBlock::new(move |error: *mut NSError| {
            let result = if error.is_null() {
                Ok(())
            } else {
                // SAFETY: a non-null error is a valid NSError.
                Err(unsafe { &*error }.localizedDescription().to_string())
            };
            let _ = tx.send(result);
        });
        center.addNotificationRequest_withCompletionHandler(&request, Some(&handler));
        match rx.recv_timeout(QUERY_TIMEOUT) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(io::Error::other(err)),
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the notification center did not answer",
            )),
        }
    }

    /// Makes clicks on jiyu's notifications copy their text, calling
    /// `on_copy` with it. Call once, before sending.
    pub fn handle_clicks(on_copy: fn(&str)) -> io::Result<()> {
        static DELEGATE: OnceLock<usize> = OnceLock::new();

        let center = center()?;
        DELEGATE.get_or_init(|| {
            let delegate = Delegate::new(on_copy);
            center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            // The center holds its delegate weakly; keep ours for the
            // life of the process.
            Retained::into_raw(delegate) as usize
        });
        Ok(())
    }

    unsafe extern "C" {
        /// `dispatch_main` from libdispatch, which every macOS process
        /// links through libSystem. One function is not worth a crate.
        fn dispatch_main() -> !;
    }

    /// Runs the main dispatch queue on this thread, forever. The
    /// notification center may deliver clicks there.
    pub fn run_main_queue() -> ! {
        // SAFETY: the call never returns and has no arguments to get wrong.
        unsafe { dispatch_main() }
    }

    fn copy_to_clipboard(text: &str) -> bool {
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        // SAFETY: NSPasteboardTypeString is a constant AppKit defines.
        pasteboard.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString })
    }

    struct Ivars {
        on_copy: fn(&str),
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and Delegate
        // does not implement Drop.
        #[unsafe(super(NSObject))]
        #[name = "JiyuNotificationDelegate"]
        #[ivars = Ivars]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(
                &self,
                _center: &UNUserNotificationCenter,
                response: &UNNotificationResponse,
                completion_handler: &DynBlock<dyn Fn()>,
            ) {
                // SAFETY: a constant UserNotifications defines.
                let default = unsafe { UNNotificationDefaultActionIdentifier };
                if response.actionIdentifier().isEqualToString(default) {
                    let user_info = response.notification().request().content().userInfo();
                    let text = user_info
                        .objectForKey(&NSString::from_str(COPY_KEY))
                        .and_then(|value| value.downcast::<NSString>().ok());
                    if let Some(text) = text {
                        let text = text.to_string();
                        if copy_to_clipboard(&text) {
                            (self.ivars().on_copy)(&text);
                        }
                    }
                }
                completion_handler.call(());
            }

            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                completion_handler: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                // jiyu has no window, so show the banner even when macOS
                // counts it as the frontmost app.
                completion_handler.call((
                    UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List,
                ));
            }
        }
    );

    impl Delegate {
        fn new(on_copy: fn(&str)) -> Retained<Self> {
            let this = Self::alloc().set_ivars(Ivars { on_copy });
            // SAFETY: NSObject's init.
            unsafe { msg_send![super(this), init] }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod other {
    use super::{Duration, Permission, io};

    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "desktop notifications are not implemented on this OS yet",
        )
    }

    pub fn available() -> bool {
        false
    }

    pub fn permission() -> io::Result<Permission> {
        Err(unsupported())
    }

    pub fn request_permission(_wait: Duration) -> io::Result<Option<bool>> {
        Err(unsupported())
    }

    pub fn send(_title: &str, _body: &str, _copy: &str) -> io::Result<()> {
        Err(unsupported())
    }

    pub fn handle_clicks(_on_copy: fn(&str)) -> io::Result<()> {
        Err(unsupported())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outside_the_app_bundle_every_entry_point_refuses_instead_of_aborting() {
        assert!(!available());
        let refused = |err: io::Error| assert_eq!(err.kind(), io::ErrorKind::Unsupported, "{err}");
        refused(permission().unwrap_err());
        refused(request_permission(Duration::from_millis(1)).unwrap_err());
        refused(
            send(
                "jiyu",
                "https://main.shop.localhost",
                "https://main.shop.localhost",
            )
            .unwrap_err(),
        );
        refused(handle_clicks(|_| {}).unwrap_err());
    }
}
