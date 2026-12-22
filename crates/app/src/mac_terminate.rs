//! Quits that macOS starts outside the app: the Dock menu's Quit, a `quit` Apple Event,
//! and log out, restart or shutdown. AppKit sends them to `terminate:`, which GPUI ends
//! right away. This adds `applicationShouldTerminate:` to GPUI's app delegate so these
//! quits follow the same rule as Cmd+Q and the tray during a call:
//!
//! - The user quit (Dock, Apple Event): ask first, like Cmd+Q, then answer AppKit.
//! - The system logs out, restarts or shuts down: do not ask, hang up, then quit.
//! - No call, or the app asked to quit itself: quit at once, as before.

/// Why macOS wants the app to quit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuitReason {
    /// The Dock menu, a `quit` Apple Event from another app, or anything else.
    User,
    /// Log out, restart or shutdown.
    System,
}

/// What `applicationShouldTerminate:` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Terminate {
    /// Quit at once (`NSTerminateNow`).
    Now,
    /// Answer later (`NSTerminateLater`), after the question in the main window.
    Ask,
    /// Answer later (`NSTerminateLater`), after the call has ended.
    HangUp,
}

/// Four-character Apple Event codes, as in `AERegistry.h`.
const fn four_cc(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

/// `kAEQuitReason` values that mean log out, restart or shutdown.
const SYSTEM_QUIT_REASONS: [u32; 6] = [
    four_cc(b"logo"), // kAELogOut
    four_cc(b"rlgo"), // kAEReallyLogOut
    four_cc(b"rrst"), // kAEShowRestartDialog
    four_cc(b"rsdn"), // kAEShowShutdownDialog
    four_cc(b"rest"), // kAERestart
    four_cc(b"shut"), // kAEShutDown
];

/// The reason for a quit from the `kAEQuitReason` attribute of the current `quit`
/// Apple Event. No event, or no reason, is a quit by the user.
pub(crate) fn quit_reason(code: Option<u32>) -> QuitReason {
    match code {
        Some(code) if SYSTEM_QUIT_REASONS.contains(&code) => QuitReason::System,
        _ => QuitReason::User,
    }
}

/// The code in a `kAEQuitReason` descriptor. Its type is not documented: read a
/// `typeEnumerated` one as an enum and anything else as a type code, and when that
/// yields nothing (0: no such coercion) try the other. `as_type` and `as_enum` are
/// `typeCodeValue` and `enumCodeValue`, which coerce and return 0 when they cannot.
pub(crate) fn reason_code(
    descriptor_type: u32,
    as_type: impl FnOnce() -> u32,
    as_enum: impl FnOnce() -> u32,
) -> Option<u32> {
    let code = if descriptor_type == four_cc(b"enum") {
        match as_enum() {
            0 => as_type(),
            code => code,
        }
    } else {
        match as_type() {
            0 => as_enum(),
            code => code,
        }
    };
    (code != 0).then_some(code)
}

/// Decides `applicationShouldTerminate:`. `app_quit`: the app asked to quit itself
/// (Cmd+Q after its question, an update, a restart); it is never asked twice.
pub(crate) fn decide(app_quit: bool, in_call: bool, reason: QuitReason) -> Terminate {
    if app_quit || !in_call {
        return Terminate::Now;
    }
    match reason {
        QuitReason::User => Terminate::Ask,
        QuitReason::System => Terminate::HangUp,
    }
}

#[cfg(target_os = "macos")]
pub(crate) use glue::{attach, install, note_calls, reply};

#[cfg(target_os = "macos")]
mod glue {
    use std::cell::{Cell, RefCell};
    use std::ffi::c_char;

    use gpui_kit::*;
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{class, ffi, msg_send, sel};

    use super::{Terminate, decide, four_cc, quit_reason, reason_code};
    use crate::app_state::AppState;
    use crate::quit::QuitFrom;

    /// `NSApplicationTerminateReply`.
    const NS_TERMINATE_NOW: usize = 1;
    const NS_TERMINATE_LATER: usize = 2;
    /// GPUI's app delegate class, built in `gpui-pre-macos`.
    const DELEGATE_CLASS: &std::ffi::CStr = c"GPUIApplicationDelegate";
    /// `NSApplicationTerminateReply (NSApplication *)`: an `NSUInteger` return.
    const SIGNATURE: &std::ffi::CStr = c"Q@:@";

    thread_local! {
        static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };
        /// Mirrors `AppState::in_call`; AppKit asks while the app cannot be borrowed.
        static IN_CALL: Cell<bool> = const { Cell::new(false) };
    }

    /// Adds `applicationShouldTerminate:` to GPUI's app delegate. Call it before the app
    /// runs: AppKit may cache what the delegate answers when it is set.
    pub(crate) fn install() {
        app_base::app_quit::set_replier(send_reply);
        let Some(class) = AnyClass::get(DELEGATE_CLASS) else {
            log::warn!("{DELEGATE_CLASS:?} not found: Dock quit will not ask during a call");
            return;
        };
        let handler: extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize =
            should_terminate;
        // SAFETY: the signature matches `SIGNATURE`; the runtime calls `imp` with it.
        let added = unsafe {
            let imp: Imp = std::mem::transmute::<
                extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize,
                Imp,
            >(handler);
            ffi::class_addMethod(
                (class as *const AnyClass).cast_mut(),
                sel!(applicationShouldTerminate:),
                imp,
                SIGNATURE.as_ptr().cast::<c_char>(),
            )
        };
        if !added.as_bool() {
            log::warn!("applicationShouldTerminate: already exists on {DELEGATE_CLASS:?}");
        }
    }

    /// Gives the handler the app and keeps its call state current. A quit AppKit
    /// waits for is answered by the question; when the call ends or a window closes
    /// (which may take the question with it), `quit::settle` answers it instead.
    pub(crate) fn attach(state: &Entity<AppState>, cx: &mut App) {
        APP.with(|app| *app.borrow_mut() = Some(cx.to_async()));
        IN_CALL.set(any_in_call(state, cx));
        cx.observe(state, |state, cx| {
            IN_CALL.set(any_in_call(&state, cx));
            crate::quit::settle(cx);
        })
        .detach();
        // Deferred: a call window closes as its call ends; settle sees the call gone.
        cx.on_window_closed(|cx, _| cx.defer(crate::quit::settle))
            .detach();
    }

    /// A call in any loaded org counts, not only in the org `attach` was given.
    pub(crate) fn note_calls(state: &Entity<AppState>, cx: &mut App) {
        IN_CALL.set(any_in_call(state, cx));
        crate::quit::settle(cx);
    }

    fn any_in_call(state: &Entity<AppState>, cx: &App) -> bool {
        match crate::loaded_orgs::handle(cx) {
            Some(orgs) => orgs
                .read(cx)
                .states()
                .iter()
                .any(|state| state.read(cx).in_call()),
            None => state.read(cx).in_call(),
        }
    }

    /// Answers a waiting `applicationShouldTerminate:`. Returns false when none waits.
    /// A no goes out at once, so a log out right after is not refused by it; a yes goes
    /// out from its own task: it ends in `applicationWillTerminate:`, which needs the
    /// app not to be borrowed (see `app_quit::answer`).
    ///
    /// The no is sent from inside an app update. `replyToApplicationShouldTerminate:NO`
    /// ends AppKit's wait and returns; it calls no delegate method, so GPUI is not
    /// entered again. The wait itself unwinds once control is back in the run loop.
    pub(crate) fn reply(quit: bool, cx: &App) -> bool {
        app_base::app_quit::answer(quit, |send| {
            cx.foreground_executor()
                .spawn(async move { send(true) })
                .detach();
        })
    }

    fn send_reply(quit: bool) {
        // SAFETY: main thread; `NSApp` exists while the app runs.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let _: () = msg_send![app, replyToApplicationShouldTerminate: quit];
        }
    }

    /// A `terminate:` can arrive while AppKit still waits for the answer to an earlier
    /// one, e.g. a log out while the Dock question shows. AppKit does not document
    /// whether it then calls this again or drops the second `terminate:`. Both work:
    ///
    /// - Called again: it decides like the first time. A log out hangs up (closing the
    ///   question), a second Dock quit brings the question forward, the app's own quit
    ///   goes through. Only one answer is ever sent (`app_quit::take_reply`); it ends
    ///   the wait, whichever `terminate:` it was meant for.
    /// - Dropped: the earlier question stays and its answer ends the wait. A log out
    ///   then waits for the user, which macOS reports as an interrupted log out.
    ///
    /// Either way the app assumes AppKit takes each answer for whichever `terminate:` it
    /// waits on at that moment. A no is therefore sent at once (`reply`), never queued
    /// behind a log out that arrives after the user kept the app open.
    extern "C-unwind" fn should_terminate(
        _this: &AnyObject,
        _cmd: Sel,
        _sender: *mut AnyObject,
    ) -> usize {
        let reason = quit_reason(current_quit_reason());
        let decision = decide(app_base::app_quit::requested(), IN_CALL.get(), reason);
        let waiting = app_base::app_quit::waiting();
        log::info!("applicationShouldTerminate: {reason:?} -> {decision:?} (waiting: {waiting})");
        if decision == Terminate::Now {
            return NS_TERMINATE_NOW;
        }
        let Some(app) = APP.with(|app| app.borrow().clone()) else {
            return NS_TERMINATE_NOW;
        };
        app_base::app_quit::wait();
        // AppKit may call this from inside its own event handling: run the quit flow
        // from a task, where the app can be borrowed.
        app.spawn(async move |cx| {
            cx.update(|cx| match decision {
                Terminate::Ask => {
                    // The Dock menu does not bring the app forward.
                    cx.activate(true);
                    crate::quit::request(QuitFrom::MainWindow, cx);
                }
                Terminate::HangUp => crate::quit::hang_up_for_system(cx),
                Terminate::Now => {}
            });
        })
        .detach();
        NS_TERMINATE_LATER
    }

    /// The `kAEQuitReason` of the Apple Event being handled, when it is a `quit`.
    fn current_quit_reason() -> Option<u32> {
        // SAFETY: main thread; the manager and its current event are Foundation objects
        // valid for the duration of this call.
        unsafe {
            let manager: *mut AnyObject =
                msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
            let event: *mut AnyObject = msg_send![manager, currentAppleEvent];
            if event.is_null() {
                return None;
            }
            let event_class: u32 = msg_send![event, eventClass];
            let event_id: u32 = msg_send![event, eventID];
            if event_class != four_cc(b"aevt") || event_id != four_cc(b"quit") {
                return None;
            }
            let reason: *mut AnyObject =
                msg_send![event, attributeDescriptorForKeyword: four_cc(b"why?")];
            if reason.is_null() {
                return None;
            }
            let descriptor_type: u32 = msg_send![reason, descriptorType];
            reason_code(
                descriptor_type,
                || msg_send![reason, typeCodeValue],
                || msg_send![reason, enumCodeValue],
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{QuitReason, Terminate, decide, four_cc, quit_reason, reason_code};

    #[test]
    fn log_out_restart_and_shutdown_are_system_quits() {
        for code in [b"logo", b"rlgo", b"rrst", b"rsdn", b"rest", b"shut"] {
            assert_eq!(quit_reason(Some(four_cc(code))), QuitReason::System);
        }
    }

    #[test]
    fn a_quit_without_a_system_reason_is_the_users() {
        assert_eq!(quit_reason(None), QuitReason::User);
        assert_eq!(quit_reason(Some(four_cc(b"quit"))), QuitReason::User);
        assert_eq!(quit_reason(Some(0)), QuitReason::User);
    }

    #[test]
    fn without_a_call_the_app_quits_at_once() {
        assert_eq!(decide(false, false, QuitReason::User), Terminate::Now);
        assert_eq!(decide(false, false, QuitReason::System), Terminate::Now);
    }

    #[test]
    fn a_dock_quit_during_a_call_asks_and_a_log_out_hangs_up() {
        assert_eq!(decide(false, true, QuitReason::User), Terminate::Ask);
        assert_eq!(decide(false, true, QuitReason::System), Terminate::HangUp);
    }

    #[test]
    fn the_apps_own_quit_is_not_asked_twice() {
        assert_eq!(decide(true, true, QuitReason::User), Terminate::Now);
        assert_eq!(decide(true, true, QuitReason::System), Terminate::Now);
    }

    #[test]
    fn a_quit_reason_reads_as_an_enum_or_a_type_code() {
        let log_out = four_cc(b"logo");
        let never = || panic!("not read");
        assert_eq!(
            reason_code(four_cc(b"enum"), never, || log_out),
            Some(log_out)
        );
        assert_eq!(
            reason_code(four_cc(b"type"), || log_out, never),
            Some(log_out)
        );
    }

    #[test]
    fn a_quit_reason_that_does_not_read_as_one_tries_the_other() {
        let log_out = four_cc(b"logo");
        assert_eq!(
            reason_code(four_cc(b"enum"), || log_out, || 0),
            Some(log_out)
        );
        assert_eq!(
            reason_code(four_cc(b"long"), || 0, || log_out),
            Some(log_out)
        );
        assert_eq!(
            quit_reason(reason_code(four_cc(b"long"), || 0, || 0)),
            QuitReason::User
        );
    }
}
