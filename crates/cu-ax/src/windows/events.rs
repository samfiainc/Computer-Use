//! Change notification over UI Automation events.
//!
//! One dedicated MTA thread owns every registration: for each watched process it registers
//! structure-changed, property-changed (name, value, toggle, expand/collapse, enabled,
//! selection, off-screen) and automation-event handlers (menus, window closed, selection,
//! text, layout, content loaded, live regions) with `TreeScope_Subtree` on each of the
//! process's top-level windows, plus — once — a focus-changed handler and a window-opened
//! handler on the desktop, through which windows that appear later get registered too.
//!
//! UIA calls the handlers on its own threads. They translate each event to the AX notification
//! name the macOS observer would post ([`crate::uia`]), mint an id for the element it is about
//! and hand it to the [`ChangeHub`]. Registrations are never added or removed from inside a
//! handler (UIA can deadlock on that); handlers only post to the thread.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ::windows::core::{implement, Interface, Ref, Result as WinResult};
use ::windows::Win32::System::Com::SAFEARRAY;
use ::windows::Win32::System::Variant::VARIANT;
use ::windows::Win32::UI::Accessibility::*;
use cu_core::{Error, Pid, Result};

use super::com::{self, Agile, Uia};
use super::{lock, mint, Registry};
use crate::change::{ChangeEvent, ChangeHub, ChangeKind};
use crate::uia::{self, event};

enum Command {
    Watch(Pid, SyncSender<Result<()>>),
    Window(Agile<IUIAutomationElement>),
}

/// What the handlers need: where to deliver, and which processes are watched.
pub struct Sink {
    hub: Arc<ChangeHub>,
    registry: Arc<Mutex<Registry>>,
    /// Events seen per watched process.
    watched: Mutex<HashMap<Pid, Arc<AtomicU64>>>,
    commands: Mutex<Option<Sender<Command>>>,
}

impl Sink {
    fn counter(&self, pid: Pid) -> Option<Arc<AtomicU64>> {
        lock(&self.watched).get(&pid).cloned()
    }

    fn emit(&self, sender: &IUIAutomationElement, notification: &'static str) {
        let pid = com::process_id(sender);
        let Some(counter) = self.counter(pid) else { return };
        counter.fetch_add(1, Ordering::AcqRel);
        if !self.hub.wants(pid) {
            return;
        }
        let props = uia::UiaProps { control_type: com::control_type(sender), ..Default::default() };
        let (role, _) = uia::role_for(&props, uia::Context::Normal);
        let element = Some(mint(&self.registry, pid, sender, role, None));
        self.hub.emit(&ChangeEvent {
            pid,
            kind: ChangeKind::from_notification(notification),
            notification,
            element,
            at: Instant::now(),
        });
    }
}

#[implement(
    IUIAutomationEventHandler,
    IUIAutomationPropertyChangedEventHandler,
    IUIAutomationStructureChangedEventHandler,
    IUIAutomationFocusChangedEventHandler
)]
struct Handler {
    sink: Arc<Sink>,
}

impl IUIAutomationEventHandler_Impl for Handler_Impl {
    fn HandleAutomationEvent(
        &self,
        sender: Ref<IUIAutomationElement>,
        eventid: UIA_EVENT_ID,
    ) -> WinResult<()> {
        let (Some(sender), Some(name)) = (sender.as_ref(), uia::event_notification(eventid.0)) else {
            return Ok(());
        };
        self.sink.emit(sender, name);
        if eventid.0 == event::WINDOW_OPENED && self.sink.counter(com::process_id(sender)).is_some() {
            if let Some(commands) = lock(&self.sink.commands).as_ref() {
                let _ = commands.send(Command::Window(Agile(sender.clone())));
            }
        }
        Ok(())
    }
}

impl IUIAutomationPropertyChangedEventHandler_Impl for Handler_Impl {
    fn HandlePropertyChangedEvent(
        &self,
        sender: Ref<IUIAutomationElement>,
        propertyid: UIA_PROPERTY_ID,
        _newvalue: &VARIANT,
    ) -> WinResult<()> {
        if let Some(sender) = sender.as_ref() {
            if let Some(name) = uia::property_notification(propertyid.0, com::control_type(sender)) {
                self.sink.emit(sender, name);
            }
        }
        Ok(())
    }
}

impl IUIAutomationStructureChangedEventHandler_Impl for Handler_Impl {
    fn HandleStructureChangedEvent(
        &self,
        sender: Ref<IUIAutomationElement>,
        changetype: StructureChangeType,
        _runtimeid: *const SAFEARRAY,
    ) -> WinResult<()> {
        if let Some(sender) = sender.as_ref() {
            self.sink.emit(sender, uia::structure_notification(changetype.0));
        }
        Ok(())
    }
}

impl IUIAutomationFocusChangedEventHandler_Impl for Handler_Impl {
    fn HandleFocusChangedEvent(&self, sender: Ref<IUIAutomationElement>) -> WinResult<()> {
        if let Some(sender) = sender.as_ref() {
            self.sink.emit(sender, "AXFocusedUIElementChanged");
        }
        Ok(())
    }
}

/// The event thread and its registrations. Dropping it unregisters everything.
pub struct Events {
    sink: Arc<Sink>,
    commands: Sender<Command>,
    reply_timeout: Duration,
}

impl Events {
    /// Start the event thread over `uia` (shared with the backend).
    pub fn start(
        uia: Arc<Agile<Uia>>,
        hub: Arc<ChangeHub>,
        registry: Arc<Mutex<Registry>>,
        timeout: Duration,
    ) -> Result<Self> {
        let (commands, inbox) = mpsc::channel();
        let sink = Arc::new(Sink {
            hub,
            registry,
            watched: Mutex::new(HashMap::new()),
            commands: Mutex::new(Some(commands.clone())),
        });
        let thread_sink = sink.clone();
        std::thread::Builder::new()
            .name("cu-ax-uia-events".into())
            .spawn(move || run(&uia, thread_sink, inbox, timeout))
            .map_err(Error::Io)?;
        Ok(Self { sink, commands, reply_timeout: timeout * 4 + Duration::from_secs(1) })
    }

    /// Register handlers for `pid` (once; later calls return at once).
    pub fn watch(&self, pid: Pid) -> Result<()> {
        if self.sink.counter(pid).is_some() {
            return Ok(());
        }
        let (reply, answer) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Watch(pid, reply))
            .map_err(|_| Error::other("the UI Automation event thread has stopped"))?;
        answer.recv_timeout(self.reply_timeout).unwrap_or_else(|_| {
            Err(Error::Timeout(
                self.reply_timeout,
                format!("registering UI Automation event handlers for {pid}"),
            ))
        })
    }

    /// Events seen for `pid`, if it is watched.
    pub fn count(&self, pid: Pid) -> Option<u64> {
        self.sink.counter(pid).map(|c| c.load(Ordering::Acquire))
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        // Closing every sender ends the thread, which removes all handlers.
        lock(&self.sink.commands).take();
    }
}

struct Registrar<'a> {
    uia: &'a Uia,
    automation: IUIAutomationEventHandler,
    property: IUIAutomationPropertyChangedEventHandler,
    structure: IUIAutomationStructureChangedEventHandler,
    focus: IUIAutomationFocusChangedEventHandler,
    global: bool,
    windows: HashSet<Vec<i32>>,
}

impl Registrar<'_> {
    fn global(&mut self) -> WinResult<()> {
        if self.global {
            return Ok(());
        }
        let uia = self.uia;
        // SAFETY: plain COM calls on live interfaces, made from this MTA thread.
        unsafe {
            uia.automation.AddFocusChangedEventHandler(&uia.identity, &self.focus)?;
            uia.automation.AddAutomationEventHandler(
                UIA_EVENT_ID(event::WINDOW_OPENED),
                &uia.root,
                com::SCOPE_SUBTREE,
                &uia.identity,
                &self.automation,
            )?;
        }
        self.global = true;
        Ok(())
    }

    fn window(&mut self, window: &IUIAutomationElement) -> WinResult<()> {
        let rid = com::runtime_id(window);
        if !rid.is_empty() && !self.windows.insert(rid) {
            return Ok(());
        }
        let uia = self.uia;
        let properties: Vec<UIA_PROPERTY_ID> =
            uia::WATCHED_PROPERTIES.iter().map(|&p| UIA_PROPERTY_ID(p)).collect();
        // SAFETY: plain COM calls on live interfaces, made from this MTA thread.
        unsafe {
            uia.automation.AddStructureChangedEventHandler(
                window,
                com::SCOPE_SUBTREE,
                &uia.identity,
                &self.structure,
            )?;
            uia.automation.AddPropertyChangedEventHandlerNativeArray(
                window,
                com::SCOPE_SUBTREE,
                &uia.identity,
                &self.property,
                &properties,
            )?;
            for &id in uia::WATCHED_EVENTS {
                uia.automation.AddAutomationEventHandler(
                    UIA_EVENT_ID(id),
                    window,
                    com::SCOPE_SUBTREE,
                    &uia.identity,
                    &self.automation,
                )?;
            }
        }
        Ok(())
    }

    fn process(&mut self, pid: Pid) -> WinResult<()> {
        self.global()?;
        for window in self.uia.windows_of(pid, &self.uia.identity)? {
            self.window(&window)?;
        }
        Ok(())
    }
}

fn run(uia: &Agile<Uia>, sink: Arc<Sink>, inbox: Receiver<Command>, timeout: Duration) {
    com::ensure_mta();
    let automation: IUIAutomationEventHandler = Handler { sink: sink.clone() }.into();
    let interfaces = (|| {
        WinResult::Ok((
            automation.cast::<IUIAutomationPropertyChangedEventHandler>()?,
            automation.cast::<IUIAutomationStructureChangedEventHandler>()?,
            automation.cast::<IUIAutomationFocusChangedEventHandler>()?,
        ))
    })();
    let Ok((property, structure, focus)) = interfaces else { return };
    let mut registrar =
        Registrar { uia, automation, property, structure, focus, global: false, windows: HashSet::new() };
    for command in inbox {
        match command {
            Command::Watch(pid, reply) => {
                let result = registrar
                    .process(pid)
                    .map(|()| {
                        lock(&sink.watched).entry(pid).or_default();
                    })
                    .map_err(|e| com::error(&e, "register UI Automation event handlers", timeout));
                let _ = reply.send(result);
            }
            Command::Window(window) => {
                let _ = registrar.window(&window);
            }
        }
    }
    // SAFETY: plain COM call, from the thread that registered everything.
    let _ = unsafe { uia.automation.RemoveAllEventHandlers() };
}
