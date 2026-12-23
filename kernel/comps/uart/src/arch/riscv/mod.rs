// SPDX-License-Identifier: MPL-2.0

use fdt::node::NodeProperty;
use ostd::arch::boot::DEVICE_TREE;

mod ns16550a;
mod sifive;

pub(super) fn init() {
    let device_tree = DEVICE_TREE.get().unwrap();

    let find_uart_fn = |ids: &[&str]| {
        let candidates = device_tree.all_nodes().filter(|node| {
            node.compatible()
                .is_some_and(|compatible| compatible.all().any(|id| ids.contains(&id)))
        });
        first_available(candidates.map(|node| (node, node.property("status"))))
    };

    if let Some(ns16550a_node) = find_uart_fn(&ns16550a::FDT_COMPATIBLES) {
        ns16550a::init(ns16550a_node);
        return;
    }

    if let Some(sifive_node) = find_uart_fn(&sifive::FDT_COMPATIBLES) {
        sifive::init(sifive_node);
    }
}

// Pick the first available port in device-tree order for a single driver.
fn first_available<'a, T>(
    ports: impl IntoIterator<Item = (T, Option<NodeProperty<'a>>)>,
) -> Option<T> {
    ports.into_iter().find_map(|(port, status)| {
        // The Devicetree Specification treats a missing status as "okay".
        // Also accept "ok", as in OSTD's RISC-V is_hart_available().
        let available = status.is_none_or(|prop| matches!(prop.as_str(), Some("okay" | "ok")));
        available.then_some(port)
    })
}

#[cfg(ktest)]
#[ostd::prelude::ktest]
fn select_first_available_uart() {
    let status_fn = |value| {
        Some(NodeProperty {
            name: "status",
            value,
        })
    };
    let disabled = status_fn(b"disabled\0");
    let okay = status_fn(b"okay\0");
    let ok = status_fn(b"ok\0");

    let ports = [(0, disabled), (1, okay), (2, None)];
    assert_eq!(first_available(ports), Some(1));
    assert_eq!(first_available([(0, None), (1, ok)]), Some(0));
    assert_eq!(first_available([(0, ok), (1, None)]), Some(0));

    let reserved = status_fn(b"reserved\0");
    let failed = status_fn(b"fail\0");
    let ports = [(0, disabled), (1, reserved), (2, failed)];
    assert_eq!(first_available(ports), None);
}
