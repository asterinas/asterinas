// SPDX-License-Identifier: MPL-2.0

use fdt::{Fdt, node::FdtNode};
use ostd::arch::boot::DEVICE_TREE;

mod ns16550a;
mod sifive;

type UartInit = fn(FdtNode);

// The order here determines the fallback priority when stdout is unavailable.
const DRIVERS: &[(&[&str], UartInit)] = &[
    (&ns16550a::FDT_COMPATIBLES, ns16550a::init),
    (&sifive::FDT_COMPATIBLES, sifive::init),
];

pub(super) fn init() {
    let device_tree = DEVICE_TREE.get().unwrap();

    // Keep the console on the firmware-selected UART when several ports exist.
    if let Some(node) = stdout_node(device_tree) {
        for &(compatibles, init_fn) in DRIVERS {
            if matches_uart(&node, compatibles) {
                init_fn(node);
                return;
            }
        }
    }

    for &(compatibles, init_fn) in DRIVERS {
        if let Some(node) = device_tree
            .all_nodes()
            .find(|node| matches_uart(node, compatibles))
        {
            init_fn(node);
            return;
        }
    }
}

fn stdout_node<'a>(device_tree: &'a Fdt<'a>) -> Option<FdtNode<'a, 'a>> {
    let chosen = device_tree.find_node("/chosen")?;
    let stdout = chosen.property("stdout-path")?.as_str()?;

    // Fdt::find_node resolves aliases but expects the path without device options.
    // See <https://devicetree-specification.readthedocs.io/en/stable/devicenodes.html#chosen-node>.
    device_tree.find_node(stdout.split(':').next()?)
}

fn matches_uart(node: &FdtNode, compatibles: &[&str]) -> bool {
    if !node
        .compatible()
        .is_some_and(|ids| ids.all().any(|id| compatibles.contains(&id)))
    {
        return false;
    }

    match node.property("status") {
        None => true,
        Some(status) => matches!(status.as_str(), Some("okay" | "ok")),
    }
}
