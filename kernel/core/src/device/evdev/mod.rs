// SPDX-License-Identifier: MPL-2.0

//! Event device (evdev) support.
//!
//! Evdev connects to each input source and registers an `eventM` child in the input class.
//! The device model creates `/dev/input/eventM` with major number 13 and a dynamic minor.
//!
//! Reference: <https://elixir.bootlin.com/linux/v6.17/source/include/uapi/linux/major.h>

mod file;

use alloc::format;
use core::{
    fmt::Debug,
    ops::Deref,
    sync::atomic::{AtomicU32, Ordering},
};

use aster_device::common::{AnyDevice, DevNum};
use aster_input::{
    class::{InputClassDevice, InputClassMember},
    event_type_codes::SynEvent,
    input_dev::InputEvent,
    input_handler::{ConnectError, InputHandler, InputHandlerClass},
};
use aster_systree::SysObj;
use device_id::{DeviceId, MajorId, MinorId};
use file::{
    EVDEV_BUFFER_SIZE, EvdevEvent, EvdevFile, EvdevFileInner, is_syn_dropped_event,
    is_syn_report_event,
};
use spin::Once;

use super::{
    Device, DeviceType,
    registry::char::{self, MajorIdOwner},
};
use crate::{
    fs::{devtmpfs::DevtmpfsNodeMeta, file::PerOpenFileOps},
    prelude::*,
    util::ring_buffer::RbProducer,
};

/// Major device number for evdev devices.
const EVDEV_MAJOR_ID: u16 = 13;

/// Global minor number allocator for evdev devices.
static EVDEV_MINOR_COUNTER: AtomicU32 = AtomicU32::new(0);

/// Connects an `eventM` class device to the input core and the character device registry.
#[derive(Debug)]
struct EvdevEndpoint(Arc<InputClassDevice>);

impl EvdevEndpoint {
    fn handler(&self) -> &dyn InputHandler {
        let InputClassMember::Event(handler) = self.0.payload() else {
            unreachable!("evdev endpoints always wrap event devices");
        };
        handler.as_ref()
    }
}

impl Deref for EvdevEndpoint {
    type Target = EvdevDevice;

    fn deref(&self) -> &Self::Target {
        let handler: &dyn Any = self.handler();
        handler.downcast_ref().unwrap()
    }
}

impl InputHandler for EvdevEndpoint {
    fn handle_events(&self, events: &[InputEvent]) {
        self.handler().handle_events(events);
    }
}

impl Device for EvdevEndpoint {
    fn type_(&self) -> DeviceType {
        DeviceType::Char
    }

    fn id(&self) -> DeviceId {
        self.0.devnum().unwrap().id()
    }

    fn devtmpfs_meta(&self) -> Option<DevtmpfsNodeMeta> {
        // The device model creates the node when the device is added.
        None
    }

    fn open(&self) -> Result<Box<dyn PerOpenFileOps>> {
        let (file, producer) = EvdevFile::new(EVDEV_BUFFER_SIZE, Arc::downgrade(&self.0));
        self.attach_file(file.inner().clone(), producer);
        Ok(Box::new(file))
    }
}

struct EvdevDevice {
    /// Input device associated with this evdev.
    device: Arc<InputClassDevice>,
    /// List of opened evdev files with their producers.
    ///
    /// # Deadlock Prevention
    ///
    /// This lock is acquired in both the task and interrupt contexts.
    /// We must make sure that this lock is taken with the local IRQs disabled.
    /// Otherwise, we would be vulnerable to deadlock.
    opened_files: SpinLock<Vec<(Arc<EvdevFileInner>, RbProducer<EvdevEvent>)>>,
}

impl Debug for EvdevDevice {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let device_name = self.device.backend().name();
        let opened_count = self.opened_files.disable_irq().lock().len();
        f.debug_struct("EvdevDevice")
            .field("device_name", &device_name)
            .field("opened_count", &opened_count)
            .finish_non_exhaustive()
    }
}

impl EvdevDevice {
    fn new(device: Arc<InputClassDevice>) -> Self {
        Self {
            device,
            opened_files: SpinLock::new(Vec::new()),
        }
    }

    /// Adds an opened evdev file to this evdev device.
    fn attach_file(&self, file: Arc<EvdevFileInner>, producer: RbProducer<EvdevEvent>) {
        let mut opened_files = self.opened_files.disable_irq().lock();
        opened_files.push((file, producer));
    }

    /// Removes the closed evdev file from this evdev device.
    pub(self) fn detach_closed_file(&self, file: &Arc<EvdevFileInner>) {
        let mut opened_files = self.opened_files.disable_irq().lock();
        let pos = opened_files
            .iter()
            .position(|(f, _)| Arc::ptr_eq(f, file))
            .unwrap();
        opened_files.swap_remove(pos);
    }

    pub(self) fn with_producer_locked<F>(&self, file: &Arc<EvdevFileInner>, f: F)
    where
        F: FnOnce(&mut RbProducer<EvdevEvent>),
    {
        let mut opened_files = self.opened_files.disable_irq().lock();
        let pos = opened_files
            .iter()
            .position(|(f, _)| Arc::ptr_eq(f, file))
            .unwrap();
        f(&mut opened_files[pos].1)
    }

    /// Distributes events to all opened evdev files.
    fn pass_events(&self, events: &[InputEvent]) {
        // No need to disable IRQs because this method can only be called in the interrupt context.
        let mut opened_files = self.opened_files.lock();

        // Send events to all opened evdev files using their producers.
        for (file, producer) in opened_files.iter_mut() {
            for event in events {
                // Read the current time according to the opened evdev file's clock type.
                let time = file.read_clock();

                // When the buffer is full and a new event arrives, Linux drops all unconsumed
                // events and queues a `SYN_DROPPED` event with the new one [1].
                //
                // We follow the Linux implementation to try to drop unconsumed events. However, if
                // there is a concurrent consumer, `try_clear_with_producer_locked` may not be able
                // to make progress because we're in the interrupt context. So we will always push
                // a `SYN_DROPPED` event when the buffer is almost full to indicate that events are
                // about to be dropped. This should match the correct semantics of the
                // `SYN_DROPPED` event [2].
                //
                // [1]: https://elixir.bootlin.com/linux/v6.17.9/source/drivers/input/evdev.c#L221-L225
                // [2]: https://elixir.bootlin.com/linux/v6.17.9/source/Documentation/input/event-codes.rst#L113-L118
                if producer.free_len() <= 1 {
                    file.try_clear_with_producer_locked();

                    let dropped_event = EvdevEvent::from_event_and_time(
                        &InputEvent::from_sync_event(SynEvent::Dropped),
                        time,
                    );
                    // This fails if the buffer is full and `try_clear_with_producer_locked` cannot
                    // make progress. A `SYN_DROPPED` event must have already been pushed.
                    if producer.push(dropped_event).is_some() {
                        file.increment_packet_count();
                    }
                }

                let timed_event = EvdevEvent::from_event_and_time(event, time);
                if is_syn_dropped_event(&timed_event) {
                    // This is a bug in the device driver. We ignore the event to prevent bugs in
                    // the device drivers from breaking the invariant of the packet count.
                    ostd::warn!(
                        "Received dropped event from evdev device '{}'",
                        self.device.backend().name()
                    );
                    continue;
                }
                if producer.push(timed_event).is_some() && is_syn_report_event(&timed_event) {
                    file.increment_packet_count();
                }
            }
        }
    }
}

impl InputHandler for EvdevDevice {
    fn handle_events(&self, events: &[InputEvent]) {
        self.pass_events(events);
    }
}

/// The evdev handler class that creates device nodes for input devices.
#[derive(Debug)]
struct EvdevHandlerClass;

impl InputHandlerClass for EvdevHandlerClass {
    fn name(&self) -> &str {
        "evdev"
    }

    fn connect(
        &self,
        source: &Arc<InputClassDevice>,
    ) -> Result<Arc<dyn InputHandler>, ConnectError> {
        if !matches!(source.payload(), InputClassMember::Source(_)) {
            unreachable!("the input core only connects handlers to input sources");
        }

        let minor = EVDEV_MINOR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let id = DeviceId::new(MajorId::new(EVDEV_MAJOR_ID), MinorId::new(minor));
        let evdev = Box::new(EvdevDevice::new(source.clone()));
        let event = InputClassDevice::builder(
            source.class(),
            format!("event{minor}"),
            InputClassMember::Event(evdev),
        )
        .parent(source.clone())
        .devnum(DevNum::char(id))
        .build();

        let endpoint = Arc::new(EvdevEndpoint(event.clone()));
        char::register(endpoint.clone()).map_err(|_| ConnectError::DeviceNodeCreationFailed)?;

        if let Err(err) = aster_device::add_device(&event) {
            char::unregister(id).unwrap();
            ostd::warn!("cannot register event{minor}: {err:?}");
            return Err(ConnectError::DeviceNodeCreationFailed);
        }

        Ok(endpoint)
    }

    fn disconnect(&self, source: &Arc<InputClassDevice>) {
        let event = source.class().devices().into_iter().find(|device| {
            matches!(device.payload(), InputClassMember::Event(_))
                && device
                    .parent()
                    .is_some_and(|parent| parent.id() == source.id())
        });

        let Some(event) = event else {
            ostd::warn!("no evdev device for {}", source.backend().name());
            return;
        };

        let id = event.devnum().unwrap().id();
        if let Err(err) = aster_device::remove_device(&event) {
            ostd::warn!("cannot remove evdev device {id:?}: {err:?}");
            return;
        }

        if let Err(err) = char::unregister(id) {
            ostd::warn!("cannot unregister evdev device {id:?}: {err:?}");
        }
    }
}

pub(super) fn init_in_first_kthread() {
    use aster_input::input_handler::RegisteredInputHandlerClass;

    static EVDEV_MAJOR: Once<MajorIdOwner> = Once::new();
    EVDEV_MAJOR.call_once(|| char::acquire_major(MajorId::new(EVDEV_MAJOR_ID)).unwrap());

    static REGISTERED_EVDDEV_CLASS: Once<RegisteredInputHandlerClass> = Once::new();
    let handler_class = Arc::new(EvdevHandlerClass);
    let handle = aster_input::register_handler_class(handler_class);
    REGISTERED_EVDDEV_CLASS.call_once(|| handle);

    ostd::info!("Evdev device support initialized");
}
