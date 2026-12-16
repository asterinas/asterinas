// SPDX-License-Identifier: MPL-2.0

pub(in crate::kvm) struct VmArch {}

impl VmArch {
    pub(in crate::kvm)  fn new() -> Self {
        Self {}
    }

    pub(in crate::kvm)  fn init(&self){
        ostd::arch::vm::set_guest_trap_for_cpu();
    }
}
