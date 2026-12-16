//! Power events and lease sleep policy. The backend owns the OS subscription.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use ultra_domain::SleepPolicy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerEvent {
    CanSystemSleep { msg_id: usize },
    SystemWillSleep { msg_id: usize },
    SystemHasPoweredOn,
}

/// Backends must return each event to at most one subscriber.
pub trait PowerBackend: Send + Sync + 'static {
    fn acquire_assertion(&self) -> Result<u32, i32>;
    fn release_assertion(&self, assertion: u32) -> Result<(), i32>;
    fn allow_power_change(&self, msg_id: usize) -> Result<(), i32>;
    fn cancel_power_change(&self, msg_id: usize) -> Result<(), i32>;
    fn take_events(&self) -> Option<mpsc::Receiver<PowerEvent>>;
    /// Stop delivering new events before the receiver is drained.
    fn stop_events(&self) {}
}

/// Hooks must be thread safe. A timed-out stop may continue after acknowledgement.
pub trait PowerActionHandler: Send + Sync + 'static {
    fn active_leases(&self) -> Vec<(String, SleepPolicy)>;
    fn stop_leases(&self, lease_ids: &[String]);
    fn reconcile_on_wake(&self);
}

pub struct PowerMonitor<B: PowerBackend, H: PowerActionHandler> {
    backend: Arc<B>,
    handler: Arc<H>,
    assertion: Option<u32>,
    timeout: Duration,
    shutdown: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
}

impl<B: PowerBackend, H: PowerActionHandler> PowerMonitor<B, H> {
    pub fn new(backend: Arc<B>, handler: Arc<H>) -> Self {
        Self::with_timeout(backend, handler, Duration::from_secs(5))
    }

    pub fn with_timeout(backend: Arc<B>, handler: Arc<H>, timeout: Duration) -> Self {
        let timeout = timeout.min(Duration::from_secs(5));
        let shutdown = Arc::new(AtomicBool::new(false));
        let listener = backend.take_events().map(|events| {
            let (backend, handler, shutdown) = (
                Arc::clone(&backend),
                Arc::clone(&handler),
                Arc::clone(&shutdown),
            );
            thread::spawn(move || {
                while !shutdown.load(Ordering::Acquire) {
                    match events.recv_timeout(Duration::from_millis(25)) {
                        Ok(event) => {
                            let event_backend = Arc::clone(&backend);
                            let event_handler = Arc::clone(&handler);
                            if thread::Builder::new()
                                .name("power-event".into())
                                .spawn(move || {
                                    process_event(&*event_backend, &event_handler, timeout, event);
                                })
                                .is_err()
                            {
                                match event {
                                    PowerEvent::CanSystemSleep { msg_id }
                                    | PowerEvent::SystemWillSleep { msg_id } => {
                                        if let Err(code) = backend.allow_power_change(msg_id) {
                                            tracing::error!(
                                                code,
                                                "power change acknowledgement failed"
                                            );
                                        }
                                    }
                                    PowerEvent::SystemHasPoweredOn => {
                                        tracing::error!("power wake dispatch failed")
                                    }
                                }
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                backend.stop_events();
                // Acknowledge events already queued when the monitor stops.
                while let Ok(event) = events.try_recv() {
                    if let PowerEvent::CanSystemSleep { msg_id }
                    | PowerEvent::SystemWillSleep { msg_id } = event
                        && let Err(code) = backend.allow_power_change(msg_id)
                    {
                        tracing::error!(code, "power change acknowledgement failed");
                    }
                }
            })
        });
        Self {
            backend,
            handler,
            assertion: None,
            timeout,
            shutdown,
            listener,
        }
    }

    /// Retry a failed acquisition or release on the next call.
    pub fn sync_active_leases(&mut self, active_count: usize) -> Result<(), i32> {
        if active_count > 0 && self.assertion.is_none() {
            self.assertion = Some(self.backend.acquire_assertion()?);
        } else if active_count == 0
            && let Some(id) = self.assertion
        {
            self.backend.release_assertion(id)?;
            self.assertion = None;
        }
        Ok(())
    }

    /// Inject an event without an OS subscription.
    pub fn handle_event(&self, event: PowerEvent) {
        process_event(&*self.backend, &self.handler, self.timeout, event);
    }
}

fn process_event<B: PowerBackend, H: PowerActionHandler>(
    backend: &B,
    handler: &Arc<H>,
    timeout: Duration,
    event: PowerEvent,
) {
    match event {
        PowerEvent::CanSystemSleep { msg_id } => {
            let result = if handler.active_leases().is_empty() {
                backend.allow_power_change(msg_id)
            } else {
                backend.cancel_power_change(msg_id)
            };
            if let Err(code) = result {
                tracing::error!(code, "power change acknowledgement failed");
            }
        }
        PowerEvent::SystemWillSleep { msg_id } => {
            let deadline = Instant::now() + timeout;
            let handler = Arc::clone(handler);
            let (done, wait) = mpsc::sync_channel(1);
            // Include the lease query in the budget. A stuck hook cannot delay acknowledgement.
            let spawned = thread::Builder::new()
                .name("power-stop".into())
                .spawn(move || {
                    let ids: Vec<_> = handler
                        .active_leases()
                        .into_iter()
                        .filter_map(|(id, policy)| {
                            (policy == SleepPolicy::StopOnSleep).then_some(id)
                        })
                        .collect();
                    if !ids.is_empty() {
                        handler.stop_leases(&ids);
                    }
                    let _ = done.send(());
                });
            if spawned.is_ok() {
                let _ = wait.recv_timeout(deadline.saturating_duration_since(Instant::now()));
            }
            if let Err(code) = backend.allow_power_change(msg_id) {
                tracing::error!(code, "power change acknowledgement failed");
            }
        }
        PowerEvent::SystemHasPoweredOn => handler.reconcile_on_wake(),
    }
}

impl<B: PowerBackend, H: PowerActionHandler> Drop for PowerMonitor<B, H> {
    fn drop(&mut self) {
        if let Some(id) = self.assertion.take()
            && let Err(code) = self.backend.release_assertion(id)
        {
            tracing::error!(code, "power assertion release failed");
        }
        self.shutdown.store(true, Ordering::Release);
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{PowerBackend, PowerEvent};
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    };
    use std::thread::{self, JoinHandle};

    type CfRef = *const c_void;
    type NotificationPort = *mut c_void;
    type Callback = unsafe extern "C" fn(*mut c_void, u32, u32, *mut c_void);
    const UTF8: u32 = 0x0800_0100;
    const CAN_SLEEP: u32 = 0xe000_0270;
    const WILL_SLEEP: u32 = 0xe000_0280;
    const POWERED_ON: u32 = 0xe000_0300;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(kind: CfRef, level: u32, name: CfRef, id: *mut u32) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
        fn IORegisterForSystemPower(
            context: *mut c_void,
            port: *mut NotificationPort,
            callback: Callback,
            notifier: *mut u32,
        ) -> u32;
        fn IODeregisterForSystemPower(notifier: *mut u32) -> i32;
        fn IONotificationPortGetRunLoopSource(port: NotificationPort) -> CfRef;
        fn IONotificationPortDestroy(port: NotificationPort);
        fn IOAllowPowerChange(root: u32, id: isize) -> i32;
        fn IOCancelPowerChange(root: u32, id: isize) -> i32;
        fn IOServiceClose(root: u32) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: CfRef;
        fn CFStringCreateWithBytes(
            allocator: CfRef,
            bytes: *const u8,
            len: isize,
            encoding: u32,
            external: u8,
        ) -> CfRef;
        fn CFRelease(value: CfRef);
        fn CFRetain(value: CfRef) -> CfRef;
        fn CFRunLoopGetCurrent() -> CfRef;
        fn CFRunLoopAddSource(run_loop: CfRef, source: CfRef, mode: CfRef);
        fn CFRunLoopRemoveSource(run_loop: CfRef, source: CfRef, mode: CfRef);
        fn CFRunLoopRunInMode(mode: CfRef, seconds: f64, return_after_source_handled: u8) -> i32;
        fn CFRunLoopStop(run_loop: CfRef);
    }
    struct CfString(CfRef);
    impl CfString {
        fn new(s: &str) -> Result<Self, i32> {
            // SAFETY: The UTF-8 bytes remain valid for this call; Core Foundation copies them.
            let value = unsafe {
                CFStringCreateWithBytes(ptr::null(), s.as_ptr(), s.len() as isize, UTF8, 0)
            };
            if value.is_null() {
                Err(-1)
            } else {
                Ok(Self(value))
            }
        }
    }
    impl Drop for CfString {
        fn drop(&mut self) {
            // SAFETY: This object owns the non-null create-rule reference.
            unsafe { CFRelease(self.0) }
        }
    }
    struct CallbackContext {
        sender: Mutex<Option<mpsc::Sender<PowerEvent>>>,
        root: AtomicU32,
        stopped: AtomicBool,
    }
    unsafe extern "C" fn callback(
        context: *mut c_void,
        _service: u32,
        kind: u32,
        argument: *mut c_void,
    ) {
        let event = match kind {
            CAN_SLEEP => PowerEvent::CanSystemSleep {
                msg_id: argument as usize,
            },
            WILL_SLEEP => PowerEvent::SystemWillSleep {
                msg_id: argument as usize,
            },
            POWERED_ON => PowerEvent::SystemHasPoweredOn,
            _ => return,
        };
        // SAFETY: The context outlives registration and all callbacks.
        let context = unsafe { &*(context.cast::<CallbackContext>()) };
        let sent = context
            .sender
            .lock()
            .ok()
            .and_then(|sender| sender.as_ref().map(|sender| sender.send(event).is_ok()))
            .unwrap_or(false);
        if !sent
            && let PowerEvent::CanSystemSleep { msg_id } | PowerEvent::SystemWillSleep { msg_id } =
                event
        {
            // SAFETY: The root connection remains open until after callback teardown.
            let code = unsafe {
                IOAllowPowerChange(context.root.load(Ordering::Acquire), msg_id as isize)
            };
            if code != 0 {
                tracing::error!(code, "power change acknowledgement failed");
            }
        }
    }
    /// Owns the IOKit registration and its run-loop thread.
    pub struct MacOsPowerBackend {
        root: u32,
        run_loop: usize,
        thread: Mutex<Option<JoinHandle<()>>>,
        events: Mutex<Option<mpsc::Receiver<PowerEvent>>>,
        context: Arc<CallbackContext>,
    }
    impl MacOsPowerBackend {
        pub fn new() -> Result<Self, i32> {
            let (event_tx, event_rx) = mpsc::channel();
            let (ready_tx, ready_rx) = mpsc::sync_channel(1);
            let context = Arc::new(CallbackContext {
                sender: Mutex::new(Some(event_tx)),
                root: AtomicU32::new(0),
                stopped: AtomicBool::new(false),
            });
            let thread_context = Arc::clone(&context);
            let thread = thread::Builder::new()
                .name("power-iokit".into())
                .spawn(move || {
                    let context = Arc::into_raw(thread_context).cast_mut();
                    let mut port = ptr::null_mut();
                    let mut notifier = 0;
                    // SAFETY: Pointers refer to live local storage and the boxed callback context.
                    let root = unsafe {
                        IORegisterForSystemPower(context.cast(), &mut port, callback, &mut notifier)
                    };
                    if root == 0 || port.is_null() {
                        // SAFETY: Registration failed; reclaim any returned resources and context.
                        unsafe {
                            if notifier != 0 {
                                IODeregisterForSystemPower(&mut notifier);
                            }
                            if !port.is_null() {
                                IONotificationPortDestroy(port);
                            }
                            if root != 0 {
                                IOServiceClose(root);
                            }
                            drop(Arc::from_raw(context));
                        }
                        let _ = ready_tx.send(Err(-1));
                        return;
                    }
                    // SAFETY: `context` was just created on this thread and remains valid until teardown.
                    unsafe { &*context }.root.store(root, Ordering::Release);
                    // SAFETY: The notification port is live on its owning thread.
                    let source = unsafe { IONotificationPortGetRunLoopSource(port) };
                    if source.is_null() {
                        // SAFETY: No source was installed; unregister and free the owned resources.
                        unsafe {
                            IODeregisterForSystemPower(&mut notifier);
                            IONotificationPortDestroy(port);
                            IOServiceClose(root);
                            drop(Arc::from_raw(context));
                        }
                        let _ = ready_tx.send(Err(-1));
                        return;
                    }
                    // SAFETY: Retain the current run loop for the owner, then install the live source.
                    let run_loop = unsafe {
                        let r = CFRunLoopGetCurrent();
                        CFRetain(r);
                        CFRunLoopAddSource(r, source, kCFRunLoopDefaultMode);
                        r
                    };
                    if ready_tx.send(Ok((root, run_loop as usize))).is_ok() {
                        // SAFETY: This thread owns the installed source, context, and run loop.
                        while !unsafe { &*context }.stopped.load(Ordering::Acquire) {
                            // SAFETY: This thread owns the installed source and its run loop.
                            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.25, 0) };
                        }
                    }
                    // SAFETY: The run loop has returned, so callbacks cannot run during teardown.
                    unsafe {
                        CFRunLoopRemoveSource(run_loop, source, kCFRunLoopDefaultMode);
                        IODeregisterForSystemPower(&mut notifier);
                        IONotificationPortDestroy(port);
                        IOServiceClose(root);
                        drop(Arc::from_raw(context));
                    }
                })
                .map_err(|_| -1)?;
            match ready_rx.recv() {
                Ok(Ok((root, run_loop))) => Ok(Self {
                    root,
                    run_loop,
                    thread: Mutex::new(Some(thread)),
                    events: Mutex::new(Some(event_rx)),
                    context,
                }),
                _ => {
                    let _ = thread.join();
                    Err(-1)
                }
            }
        }
    }
    impl PowerBackend for MacOsPowerBackend {
        fn acquire_assertion(&self) -> Result<u32, i32> {
            let kind = CfString::new("PreventUserIdleSystemSleep")?;
            let name = CfString::new("Ultra Cockpit active leases")?;
            let mut id = 0;
            // SAFETY: Both CFStrings and the output pointer are valid for this call.
            let code = unsafe { IOPMAssertionCreateWithName(kind.0, 255, name.0, &mut id) };
            if code == 0 { Ok(id) } else { Err(code) }
        }
        fn release_assertion(&self, id: u32) -> Result<(), i32> {
            // SAFETY: The caller passes an assertion ID obtained from IOKit.
            let code = unsafe { IOPMAssertionRelease(id) };
            if code == 0 { Ok(()) } else { Err(code) }
        }
        fn allow_power_change(&self, id: usize) -> Result<(), i32> {
            // SAFETY: The root connection remains open while the backend is alive.
            let code = unsafe { IOAllowPowerChange(self.root, id as isize) };
            if code == 0 { Ok(()) } else { Err(code) }
        }
        fn cancel_power_change(&self, id: usize) -> Result<(), i32> {
            // SAFETY: The root connection remains open while the backend is alive.
            let code = unsafe { IOCancelPowerChange(self.root, id as isize) };
            if code == 0 { Ok(()) } else { Err(code) }
        }
        fn take_events(&self) -> Option<mpsc::Receiver<PowerEvent>> {
            self.events.lock().ok()?.take()
        }
        fn stop_events(&self) {
            if let Ok(mut sender) = self.context.sender.lock() {
                sender.take();
            }
        }
    }
    impl Drop for MacOsPowerBackend {
        fn drop(&mut self) {
            self.stop_events();
            self.context.stopped.store(true, Ordering::Release);
            // SAFETY: The retained run loop remains valid until after the thread joins.
            unsafe { CFRunLoopStop(self.run_loop as CfRef) };
            if let Ok(slot) = self.thread.get_mut()
                && let Some(thread) = slot.take()
            {
                let _ = thread.join();
            }
            // SAFETY: This balances the retain in the run-loop thread.
            unsafe { CFRelease(self.run_loop as CfRef) };
        }
    }
}
#[cfg(target_os = "macos")]
pub use macos::MacOsPowerBackend;
