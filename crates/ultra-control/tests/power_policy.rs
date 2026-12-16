use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use ultra_control::power::{PowerActionHandler, PowerBackend, PowerEvent, PowerMonitor};
use ultra_domain::SleepPolicy;

#[derive(Default)]
struct Backend {
    calls: Mutex<Vec<String>>,
}
impl PowerBackend for Backend {
    fn acquire_assertion(&self) -> Result<u32, i32> {
        self.calls.lock().unwrap().push("acquire".into());
        Ok(7)
    }
    fn release_assertion(&self, id: u32) -> Result<(), i32> {
        self.calls.lock().unwrap().push(format!("release:{id}"));
        Ok(())
    }
    fn allow_power_change(&self, id: usize) -> Result<(), i32> {
        self.calls.lock().unwrap().push(format!("allow:{id}"));
        Ok(())
    }
    fn cancel_power_change(&self, id: usize) -> Result<(), i32> {
        self.calls.lock().unwrap().push(format!("cancel:{id}"));
        Ok(())
    }
    fn take_events(&self) -> Option<mpsc::Receiver<PowerEvent>> {
        None
    }
}
#[derive(Default)]
struct Handler {
    leases: Mutex<Vec<(String, SleepPolicy)>>,
    stopped: Mutex<Vec<String>>,
    wake: Mutex<u32>,
    delay: Duration,
}
impl PowerActionHandler for Handler {
    fn active_leases(&self) -> Vec<(String, SleepPolicy)> {
        self.leases.lock().unwrap().clone()
    }
    fn stop_leases(&self, ids: &[String]) {
        thread::sleep(self.delay);
        self.stopped.lock().unwrap().extend_from_slice(ids);
    }
    fn reconcile_on_wake(&self) {
        *self.wake.lock().unwrap() += 1;
    }
}
#[test]
fn assertion_lifecycle() {
    let b = Arc::new(Backend::default());
    let h = Arc::new(Handler::default());
    {
        let mut m = PowerMonitor::new(b.clone(), h);
        m.sync_active_leases(1).unwrap();
        m.sync_active_leases(2).unwrap();
        m.sync_active_leases(0).unwrap();
        m.sync_active_leases(0).unwrap();
        m.sync_active_leases(1).unwrap();
    }
    assert_eq!(
        *b.calls.lock().unwrap(),
        ["acquire", "release:7", "acquire", "release:7"]
    );
}
#[test]
fn idle_sleep_depends_on_active_leases() {
    let b = Arc::new(Backend::default());
    let h = Arc::new(Handler::default());
    let m = PowerMonitor::new(b.clone(), h.clone());
    m.handle_event(PowerEvent::CanSystemSleep { msg_id: 1 });
    h.leases
        .lock()
        .unwrap()
        .push(("keep".into(), SleepPolicy::KeepRunning));
    m.handle_event(PowerEvent::CanSystemSleep { msg_id: 2 });
    assert_eq!(*b.calls.lock().unwrap(), ["allow:1", "cancel:2"]);
}
#[test]
fn forced_sleep_stops_only_selected_leases_and_wake_reconciles() {
    let b = Arc::new(Backend::default());
    let h = Arc::new(Handler::default());
    *h.leases.lock().unwrap() = vec![
        ("stop".into(), SleepPolicy::StopOnSleep),
        ("keep".into(), SleepPolicy::KeepRunning),
    ];
    let m = PowerMonitor::new(b.clone(), h.clone());
    m.handle_event(PowerEvent::SystemWillSleep { msg_id: 3 });
    assert_eq!(*h.stopped.lock().unwrap(), ["stop"]);
    assert_eq!(*b.calls.lock().unwrap(), ["allow:3"]);
    m.handle_event(PowerEvent::SystemHasPoweredOn);
    assert_eq!(*h.wake.lock().unwrap(), 1);
}
#[test]
fn forced_sleep_has_a_bounded_wait() {
    let b = Arc::new(Backend::default());
    let h = Arc::new(Handler {
        delay: Duration::from_millis(600),
        ..Handler::default()
    });
    h.leases
        .lock()
        .unwrap()
        .push(("stop".into(), SleepPolicy::StopOnSleep));
    let m = PowerMonitor::with_timeout(b.clone(), h, Duration::from_millis(100));
    let start = Instant::now();
    m.handle_event(PowerEvent::SystemWillSleep { msg_id: 4 });
    assert!(start.elapsed() >= Duration::from_millis(90));
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(*b.calls.lock().unwrap(), ["allow:4"]);
}
#[cfg(target_os = "macos")]
#[test]
fn real_assertion_smoke() {
    use ultra_control::power::MacOsPowerBackend;
    let backend = MacOsPowerBackend::new().unwrap();
    let id = backend.acquire_assertion().unwrap();
    backend.release_assertion(id).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn rapid_backend_create_and_drop_never_deadlocks() {
    use ultra_control::power::MacOsPowerBackend;
    for _ in 0..20 {
        let backend = MacOsPowerBackend::new().unwrap();
        drop(backend);
    }
}

struct SubscribedBackend {
    inner: Backend,
    events: Mutex<Option<mpsc::Receiver<PowerEvent>>>,
}
impl PowerBackend for SubscribedBackend {
    fn acquire_assertion(&self) -> Result<u32, i32> {
        self.inner.acquire_assertion()
    }
    fn release_assertion(&self, id: u32) -> Result<(), i32> {
        self.inner.release_assertion(id)
    }
    fn allow_power_change(&self, id: usize) -> Result<(), i32> {
        self.inner.allow_power_change(id)
    }
    fn cancel_power_change(&self, id: usize) -> Result<(), i32> {
        self.inner.cancel_power_change(id)
    }
    fn take_events(&self) -> Option<mpsc::Receiver<PowerEvent>> {
        self.events.lock().unwrap().take()
    }
}
#[test]
fn subscription_dispatches_events() {
    let (tx, rx) = mpsc::channel();
    let backend = Arc::new(SubscribedBackend {
        inner: Backend::default(),
        events: Mutex::new(Some(rx)),
    });
    let handler = Arc::new(Handler::default());
    let monitor = PowerMonitor::new(backend.clone(), handler.clone());
    tx.send(PowerEvent::SystemHasPoweredOn).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while *handler.wake.lock().unwrap() == 0 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(*handler.wake.lock().unwrap(), 1);
    drop(monitor);
}
