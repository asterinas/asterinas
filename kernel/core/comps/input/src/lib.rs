// SPDX-License-Identifier: MPL-2.0

//! Input sources and event dispatch.
//!
//! Drivers call [`register_device`] to publish an `inputN` device under the parent they supply.
//! Keep the returned [`RegisteredInputDevice`] to submit events from the driver.
//! Dropping it disconnects the handlers and removes the source from sysfs.
//!
//! Consumers such as evdev and the virtual terminal register an [`InputHandlerClass`]
//! through [`register_handler_class`] to receive events from compatible sources.

#![no_std]
#![deny(unsafe_code)]

extern crate alloc;
#[macro_use]
extern crate ostd_pod;

// Set this crate's log prefix for `ostd::log`.
macro_rules! __log_prefix {
    () => {
        "input: "
    };
}

pub mod class;
pub mod event_type_codes;
mod input_core;
pub mod input_dev;
pub mod input_handler;

use alloc::{boxed::Box, format, sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicUsize, Ordering};

use aster_device::{
    class::ClassHandle,
    common::{self, AnyDevice},
};
use component::{ComponentInitError, init_component};
use ostd::sync::Mutex;
use spin::Once;

use self::input_core::InputCore;
use crate::{
    class::{InputClass, InputClassDevice, InputClassMember},
    input_dev::{InputDevice, RegisteredInputDevice},
    input_handler::{InputHandlerClass, RegisteredInputHandlerClass},
};

/// Registers a handler class.
pub fn register_handler_class(
    handler_class: Arc<dyn InputHandlerClass>,
) -> RegisteredInputHandlerClass {
    let component = COMPONENT.get().unwrap();
    component
        .input_core
        .lock()
        .register_handler_class(handler_class.clone());
    RegisteredInputHandlerClass(handler_class)
}

/// Unregisters a handler class.
pub(crate) fn unregister_handler_class(
    handler_class: &Arc<dyn InputHandlerClass>,
) -> Option<Arc<dyn InputHandlerClass>> {
    let component = COMPONENT.get().unwrap();
    component
        .input_core
        .lock()
        .unregister_handler_class(handler_class)
}

/// Registers an input source under `parent` and connects it to existing handlers.
pub fn register_device(
    parent: Arc<dyn AnyDevice>,
    device: Box<dyn InputDevice>,
) -> common::Result<RegisteredInputDevice> {
    let component = COMPONENT.get().unwrap();
    let index = NEXT_INPUT.fetch_add(1, Ordering::Relaxed);
    let source = InputClassDevice::builder(
        &component.class,
        format!("input{index}"),
        InputClassMember::Source(device),
    )
    .parent(parent)
    .attrs(class::SOURCE_ATTRS)
    .build();

    aster_device::add_device(&source)?;

    Ok(component.input_core.lock().register_device(source))
}

fn unregister_device(source: &Arc<InputClassDevice>) {
    let component = COMPONENT.get().unwrap();
    component
        .input_core
        .lock()
        .unregister_device(source)
        .unwrap();
    aster_device::remove_device(source).unwrap();
}

/// Counts the number of registered devices.
pub fn count_devices() -> usize {
    let component = COMPONENT.get().unwrap();
    component.input_core.lock().count_devices()
}

/// Counts the number of registered handler classes.
pub fn count_handler_class() -> usize {
    let component = COMPONENT.get().unwrap();
    component.input_core.lock().count_handler_class()
}

/// Gets all registered devices.
pub fn all_devices() -> Vec<Arc<InputClassDevice>> {
    let component = COMPONENT.get().unwrap();
    component.input_core.lock().all_devices()
}

static NEXT_INPUT: AtomicUsize = AtomicUsize::new(0);
static COMPONENT: Once<Component> = Once::new();

#[init_component]
fn component_init() -> Result<(), ComponentInitError> {
    let component = Component::init()?;
    COMPONENT.call_once(|| component);
    Ok(())
}

#[derive(Debug)]
struct Component {
    class: Arc<ClassHandle<InputClass>>,
    input_core: Mutex<InputCore>,
}

impl Component {
    fn init() -> Result<Self, ComponentInitError> {
        Ok(Self {
            class: aster_device::class::register(InputClass)
                .map_err(|_| ComponentInitError::Unknown)?,
            input_core: Mutex::new(InputCore::new()),
        })
    }
}
