// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{AtomicBool, Ordering};

use ostd::sync::{PreemptDisabled, RwLockReadGuard, RwLockWriteGuard};

use super::{
    FileCapabilities, Gid, SecureBits, Uid, group::AtomicGid, secure_bits::AtomicSecureBits,
    user::AtomicUid,
};
use crate::{
    prelude::*,
    process::credentials::capabilities::{AtomicCapSet, CapSet},
    security::lsm::hooks as lsm_hooks,
};

#[derive(Debug)]
pub(super) struct Credentials_ {
    /// The real user ID.
    ///
    /// This is the user to which the process belongs.
    ruid: AtomicUid,
    /// The effective user ID.
    ///
    /// This is used to determine the permissions granted to a process when it tries to perform
    /// various operations (e.g., system calls).
    euid: AtomicUid,
    /// The saved-set user ID.
    ///
    /// This saves a copy of the effective user ID that were set when the program was executed.
    suid: AtomicUid,
    /// The filesystem user ID.
    ///
    /// This is used to determine permissions for accessing files.
    fsuid: AtomicUid,

    /// The real group ID.
    ///
    /// This is the group to which the process belongs.
    rgid: AtomicGid,
    /// The effective group ID.
    ///
    /// This is used to determine the permissions granted to a process when it tries to perform
    /// various operations (e.g., system calls).
    egid: AtomicGid,
    /// The saved-set group ID.
    ///
    /// This saves a copy of the effective group ID that were set when the program was executed.
    sgid: AtomicGid,
    /// The filesystem group ID.
    ///
    /// This is used to determine permissions for accessing files.
    fsgid: AtomicGid,

    /// A set of additional groups to which a process belongs.
    supplementary_gids: RwLock<BTreeSet<Gid>>,

    // The Linux capabilities. They are not the capability (in `static_cap.rs`) that is enforced on
    // Rust objects.
    //
    /// Capabilities that child processes can inherit.
    inheritable_capset: AtomicCapSet,
    /// Capabilities that a process can potentially be granted.
    ///
    /// It defines the maximum set of privileges that the process could possibly have. Even if the
    /// process is not currently using these privileges, it has the potential ability to enable
    /// them.
    permitted_capset: AtomicCapSet,
    /// Capabilities that a process can actually use.
    effective_capset: AtomicCapSet,
    /// Capabilities that limit privileges granted during `execve()` and may be added to the
    /// inheritable set.
    bounding_capset: AtomicCapSet,
    /// Capabilities that are preserved across non-privileged `execve()` and automatically added to
    /// the permitted and effective sets for the new program.
    ambient_capset: AtomicCapSet,

    /// Secure bits.
    securebits: AtomicSecureBits,

    /// Whether `execve()` is forbidden from granting new privileges.
    no_new_privs: AtomicBool,
}

/// Credentials computed for a pending `execve()`.
#[derive(Clone, Copy, Debug)]
pub(in crate::process) struct ExecCred {
    ruid: Uid,
    new_euid: Uid,
    rgid: Gid,
    new_egid: Gid,
    /// Used to set `AT_SECURE`.
    secure_exec: bool,
    /// Whether `execve` honors the executable's setuid or setgid bit.
    ///
    /// A `nosuid` mount or `no_new_privs` suppresses both bits.
    /// `execve` also ignores the setgid bit if the group execute bit is clear.
    /// Honoring either bit sets this flag even if the corresponding effective ID stays the same.
    honors_setid: bool,
    permitted: CapSet,
    effective: CapSet,
    ambient: CapSet,
}

impl ExecCred {
    pub(in crate::process) const fn ruid(&self) -> Uid {
        self.ruid
    }

    pub(in crate::process) const fn new_euid(&self) -> Uid {
        self.new_euid
    }

    pub(in crate::process) const fn rgid(&self) -> Gid {
        self.rgid
    }

    pub(in crate::process) const fn new_egid(&self) -> Gid {
        self.new_egid
    }

    pub(in crate::process) const fn secure_exec(&self) -> bool {
        self.secure_exec
    }

    pub(in crate::process) const fn honors_setid(&self) -> bool {
        self.honors_setid
    }
}

impl Credentials_ {
    /// Creates a new `Credentials_`.
    ///
    /// The real, effective, saved set, and filesystem IDs will be initialized to the same ID.
    pub(super) fn new(uid: Uid, gid: Gid, capset: CapSet) -> Self {
        let mut supplementary_gids = BTreeSet::new();
        supplementary_gids.insert(gid);

        Self {
            ruid: AtomicUid::new(uid),
            euid: AtomicUid::new(uid),
            suid: AtomicUid::new(uid),
            fsuid: AtomicUid::new(uid),
            rgid: AtomicGid::new(gid),
            egid: AtomicGid::new(gid),
            sgid: AtomicGid::new(gid),
            fsgid: AtomicGid::new(gid),
            supplementary_gids: RwLock::new(supplementary_gids),
            inheritable_capset: AtomicCapSet::new(CapSet::empty()),
            permitted_capset: AtomicCapSet::new(capset),
            effective_capset: AtomicCapSet::new(capset),
            bounding_capset: AtomicCapSet::new(CapSet::all()),
            ambient_capset: AtomicCapSet::new(CapSet::empty()),
            securebits: AtomicSecureBits::new(SecureBits::new_empty()),
            no_new_privs: AtomicBool::new(false),
        }
    }

    //  ******* UID methods *******

    pub(super) fn ruid(&self) -> Uid {
        self.ruid.load(Ordering::Relaxed)
    }

    pub(super) fn euid(&self) -> Uid {
        self.euid.load(Ordering::Relaxed)
    }

    pub(super) fn suid(&self) -> Uid {
        self.suid.load(Ordering::Relaxed)
    }

    pub(super) fn fsuid(&self) -> Uid {
        self.fsuid.load(Ordering::Relaxed)
    }

    pub(super) fn set_uid(&self, uid: Uid, ctx: &Context) -> Result<()> {
        if lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
            ctx.thread_local.borrow_user_ns().as_ref(),
            ctx.posix_thread,
            CapSet::SETUID,
        ))
        .is_ok()
        {
            self.set_resuid_unchecked(Some(uid), Some(uid), Some(uid));
            return Ok(());
        }

        if uid == self.ruid() || uid == self.suid() {
            self.set_resuid_unchecked(None, Some(uid), None);
            return Ok(());
        }

        Err(errno!(
            EPERM,
            "the new UID must match the real or saved UID"
        ))
    }

    pub(super) fn set_reuid(
        &self,
        ruid: Option<Uid>,
        euid: Option<Uid>,
        ctx: &Context,
    ) -> Result<()> {
        self.check_uid_perm(ruid.as_ref(), euid.as_ref(), None, false, ctx)?;

        let should_set_suid = ruid.is_some() || euid.is_some_and(|euid| euid != self.ruid());
        let suid = if should_set_suid {
            Some(euid.unwrap_or_else(|| self.euid()))
        } else {
            None
        };
        self.set_resuid_unchecked(ruid, euid, suid);

        Ok(())
    }

    pub(super) fn set_resuid(
        &self,
        ruid: Option<Uid>,
        euid: Option<Uid>,
        suid: Option<Uid>,
        ctx: &Context,
    ) -> Result<()> {
        self.check_uid_perm(ruid.as_ref(), euid.as_ref(), suid.as_ref(), true, ctx)?;

        self.set_resuid_unchecked(ruid, euid, suid);

        Ok(())
    }

    pub(super) fn set_fsuid(&self, fsuid: Option<Uid>, ctx: &Context) -> Result<Uid, Uid> {
        let old_fsuid = self.fsuid();

        let Some(fsuid) = fsuid else {
            return Ok(old_fsuid);
        };

        if fsuid == old_fsuid {
            return Ok(old_fsuid);
        }

        if fsuid != self.ruid()
            && fsuid != self.euid()
            && fsuid != self.suid()
            && lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
                ctx.thread_local.borrow_user_ns().as_ref(),
                ctx.posix_thread,
                CapSet::SETUID,
            ))
            .is_err()
        {
            // The new filesystem UID is not one of the associated UIDs.
            return Err(old_fsuid);
        }

        self.set_fsuid_unchecked(fsuid);

        Ok(old_fsuid)
    }

    // For `setreuid`, the real UID can *NOT* be set to the old saved-set user ID,
    // For `setresuid`, the real UID can be set to the old saved-set user ID.
    fn check_uid_perm(
        &self,
        ruid: Option<&Uid>,
        euid: Option<&Uid>,
        suid: Option<&Uid>,
        ruid_may_be_old_suid: bool,
        ctx: &Context,
    ) -> Result<()> {
        let err = if let Some(ruid) = ruid
            && *ruid != self.ruid()
            && *ruid != self.euid()
            && (!ruid_may_be_old_suid || *ruid != self.suid())
        {
            errno!(EPERM, "the new real UID is not one of the associated UIDs")
        } else if let Some(euid) = euid
            && *euid != self.ruid()
            && *euid != self.euid()
            && *euid != self.suid()
        {
            errno!(
                EPERM,
                "the new effective UID is not one of the associated UIDs"
            )
        } else if let Some(suid) = suid
            && *suid != self.ruid()
            && *suid != self.euid()
            && *suid != self.suid()
        {
            errno!(
                EPERM,
                "the new saved-set UID is not one of the associated UIDs"
            )
        } else {
            return Ok(());
        };

        if lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
            ctx.thread_local.borrow_user_ns().as_ref(),
            ctx.posix_thread,
            CapSet::SETUID,
        ))
        .is_ok()
        {
            return Ok(());
        }

        Err(err)
    }

    fn set_resuid_unchecked(&self, ruid: Option<Uid>, euid: Option<Uid>, suid: Option<Uid>) {
        let old_ruid = self.ruid();
        let old_euid = self.euid();
        let old_suid = self.suid();

        let new_ruid = if let Some(ruid) = ruid {
            self.ruid.store(ruid, Ordering::Relaxed);
            ruid
        } else {
            old_ruid
        };

        let new_euid = if let Some(euid) = euid {
            self.euid.store(euid, Ordering::Relaxed);
            euid
        } else {
            old_euid
        };

        let new_suid = if let Some(suid) = suid {
            self.suid.store(suid, Ordering::Relaxed);
            suid
        } else {
            old_suid
        };

        self.set_fsuid_unchecked(new_euid);

        // If the `SECBIT_NO_SETUID_FIXUP` bit is set, do not adjust capabilities.
        // Reference: The "SECBIT_NO_SETUID_FIXUP" section in
        // <https://man7.org/linux/man-pages/man7/capabilities.7.html>.
        if self.securebits().no_setuid_fixup() {
            return;
        }

        // Begin to adjust capabilities.
        // Reference: The "Effect of user ID changes on capabilities" section in
        // <https://man7.org/linux/man-pages/man7/capabilities.7.html>.

        let had_root = old_ruid.is_root() || old_euid.is_root() || old_suid.is_root();
        let all_nonroot = !new_ruid.is_root() && !new_euid.is_root() && !new_suid.is_root();
        if had_root && all_nonroot {
            if !self.keep_capabilities() {
                self.set_permitted_capset(CapSet::empty());
                self.set_effective_capset(CapSet::empty());
            } else {
                self.clear_ambient_capset();
            }
        }

        if old_euid.is_root() && !new_euid.is_root() {
            self.set_effective_capset(CapSet::empty());
        } else if !old_euid.is_root() && new_euid.is_root() {
            let permitted = self.permitted_capset();
            self.set_effective_capset(permitted);
        }
    }

    fn set_fsuid_unchecked(&self, fsuid: Uid) {
        let old_fsuid = self.fsuid();
        self.fsuid.store(fsuid, Ordering::Relaxed);

        if old_fsuid.is_root() && !fsuid.is_root() {
            // Reference: The "Effect of user ID changes on capabilities" section in
            // <https://man7.org/linux/man-pages/man7/capabilities.7.html>.
            let cap_to_remove = CapSet::CHOWN
                | CapSet::DAC_OVERRIDE
                | CapSet::FOWNER
                | CapSet::DAC_READ_SEARCH
                | CapSet::FSETID
                | CapSet::LINUX_IMMUTABLE
                | CapSet::MAC_OVERRIDE
                | CapSet::MKNOD;
            let old_cap = self.effective_capset();
            self.set_effective_capset(old_cap - cap_to_remove);
        }
    }

    //  ******* GID methods *******

    pub(super) fn rgid(&self) -> Gid {
        self.rgid.load(Ordering::Relaxed)
    }

    pub(super) fn egid(&self) -> Gid {
        self.egid.load(Ordering::Relaxed)
    }

    pub(super) fn sgid(&self) -> Gid {
        self.sgid.load(Ordering::Relaxed)
    }

    pub(super) fn fsgid(&self) -> Gid {
        self.fsgid.load(Ordering::Relaxed)
    }

    pub(super) fn set_gid(&self, gid: Gid, ctx: &Context) -> Result<()> {
        if lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
            ctx.thread_local.borrow_user_ns().as_ref(),
            ctx.posix_thread,
            CapSet::SETGID,
        ))
        .is_ok()
        {
            self.set_resgid_unchecked(Some(gid), Some(gid), Some(gid));
            return Ok(());
        }

        if gid == self.rgid() || gid == self.sgid() {
            self.set_resgid_unchecked(None, Some(gid), None);
            return Ok(());
        }

        Err(errno!(
            EPERM,
            "the new GID must match the real or saved GID"
        ))
    }

    pub(super) fn set_regid(
        &self,
        rgid: Option<Gid>,
        egid: Option<Gid>,
        ctx: &Context,
    ) -> Result<()> {
        self.check_gid_perm(rgid.as_ref(), egid.as_ref(), None, false, ctx)?;

        let should_set_sgid = rgid.is_some() || egid.is_some_and(|egid| egid != self.rgid());
        let sgid = if should_set_sgid {
            Some(egid.unwrap_or_else(|| self.egid()))
        } else {
            None
        };
        self.set_resgid_unchecked(rgid, egid, sgid);

        Ok(())
    }

    pub(super) fn set_resgid(
        &self,
        rgid: Option<Gid>,
        egid: Option<Gid>,
        sgid: Option<Gid>,
        ctx: &Context,
    ) -> Result<()> {
        self.check_gid_perm(rgid.as_ref(), egid.as_ref(), sgid.as_ref(), true, ctx)?;

        self.set_resgid_unchecked(rgid, egid, sgid);

        Ok(())
    }

    pub(super) fn set_fsgid(&self, fsgid: Option<Gid>, ctx: &Context) -> Result<Gid, Gid> {
        let old_fsgid = self.fsgid();

        let Some(fsgid) = fsgid else {
            return Ok(old_fsgid);
        };

        if fsgid == old_fsgid {
            return Ok(old_fsgid);
        }

        if fsgid != self.rgid()
            && fsgid != self.egid()
            && fsgid != self.sgid()
            && lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
                ctx.thread_local.borrow_user_ns().as_ref(),
                ctx.posix_thread,
                CapSet::SETGID,
            ))
            .is_err()
        {
            // The new filesystem GID is not one of the associated GIDs.
            return Err(old_fsgid);
        }

        self.set_fsgid_unchecked(fsgid);

        Ok(old_fsgid)
    }

    // For `setregid`, the real GID can *NOT* be set to the old saved-set GID,
    // For `setresgid`, the real GID can be set to the old saved-set GID.
    fn check_gid_perm(
        &self,
        rgid: Option<&Gid>,
        egid: Option<&Gid>,
        sgid: Option<&Gid>,
        rgid_may_be_old_sgid: bool,
        ctx: &Context,
    ) -> Result<()> {
        let err = if let Some(rgid) = rgid
            && *rgid != self.rgid()
            && *rgid != self.egid()
            && (!rgid_may_be_old_sgid || *rgid != self.sgid())
        {
            errno!(EPERM, "the new real GID is not one of the associated GIDs")
        } else if let Some(egid) = egid
            && *egid != self.rgid()
            && *egid != self.egid()
            && *egid != self.sgid()
        {
            errno!(
                EPERM,
                "the new effective GID is not one of the associated GIDs"
            )
        } else if let Some(sgid) = sgid
            && *sgid != self.rgid()
            && *sgid != self.egid()
            && *sgid != self.sgid()
        {
            errno!(
                EPERM,
                "the new saved-set GID is not one of the associated GIDs"
            )
        } else {
            return Ok(());
        };

        if lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
            ctx.thread_local.borrow_user_ns().as_ref(),
            ctx.posix_thread,
            CapSet::SETGID,
        ))
        .is_ok()
        {
            return Ok(());
        }

        Err(err)
    }

    fn set_resgid_unchecked(&self, rgid: Option<Gid>, egid: Option<Gid>, sgid: Option<Gid>) {
        if let Some(rgid) = rgid {
            self.rgid.store(rgid, Ordering::Relaxed);
        }

        if let Some(egid) = egid {
            self.egid.store(egid, Ordering::Relaxed);
        }

        if let Some(sgid) = sgid {
            self.sgid.store(sgid, Ordering::Relaxed);
        }

        self.set_fsgid_unchecked(self.egid());
    }

    fn set_fsgid_unchecked(&self, fsuid: Gid) {
        self.fsgid.store(fsuid, Ordering::Relaxed);
    }

    //  ******* Supplementary Groups methods *******

    pub(super) fn groups(&self) -> RwLockReadGuard<'_, BTreeSet<Gid>, PreemptDisabled> {
        self.supplementary_gids.read()
    }

    pub(super) fn groups_mut(&self) -> RwLockWriteGuard<'_, BTreeSet<Gid>, PreemptDisabled> {
        self.supplementary_gids.write()
    }

    //  ******* Linux Capabilities methods *******

    pub(super) fn inheritable_capset(&self) -> CapSet {
        self.inheritable_capset.load(Ordering::Relaxed)
    }

    pub(super) fn permitted_capset(&self) -> CapSet {
        self.permitted_capset.load(Ordering::Relaxed)
    }

    pub(super) fn effective_capset(&self) -> CapSet {
        self.effective_capset.load(Ordering::Relaxed)
    }

    pub(super) fn bounding_capset(&self) -> CapSet {
        self.bounding_capset.load(Ordering::Relaxed)
    }

    pub(super) fn set_inheritable_capset(&self, inheritable_capset: CapSet) {
        self.inheritable_capset
            .store(inheritable_capset, Ordering::Relaxed);
        self.ambient_capset.store(
            self.ambient_capset() & inheritable_capset,
            Ordering::Relaxed,
        );
    }

    pub(super) fn set_permitted_capset(&self, permitted_capset: CapSet) {
        self.permitted_capset
            .store(permitted_capset, Ordering::Relaxed);
        self.ambient_capset
            .store(self.ambient_capset() & permitted_capset, Ordering::Relaxed);
    }

    pub(super) fn set_effective_capset(&self, effective_capset: CapSet) {
        self.effective_capset
            .store(effective_capset, Ordering::Relaxed);
    }

    pub(super) fn ambient_capset(&self) -> CapSet {
        self.ambient_capset.load(Ordering::Relaxed)
    }

    pub(super) fn raise_ambient_capability(&self, capability: CapSet) -> Result<()> {
        if self.securebits().no_cap_ambient_raise() {
            return Err(errno!(
                EPERM,
                "raising ambient capabilities is forbidden by secure bits"
            ));
        }

        if !self.permitted_capset().contains(capability)
            || !self.inheritable_capset().contains(capability)
        {
            return Err(errno!(
                EPERM,
                "an ambient capability must be both permitted and inheritable"
            ));
        }

        self.ambient_capset
            .store(self.ambient_capset() | capability, Ordering::Relaxed);

        Ok(())
    }

    pub(super) fn lower_ambient_capability(&self, capability: CapSet) {
        self.ambient_capset
            .store(self.ambient_capset() - capability, Ordering::Relaxed);
    }

    pub(super) fn clear_ambient_capset(&self) {
        self.ambient_capset
            .store(CapSet::empty(), Ordering::Relaxed);
    }

    fn set_bounding_capset(&self, bounding_capset: CapSet) {
        self.bounding_capset
            .store(bounding_capset, Ordering::Relaxed);
    }

    pub(super) fn drop_bounding_capability(&self, capability: CapSet) {
        let new_bounding_capset = self.bounding_capset() - capability;
        self.set_bounding_capset(new_bounding_capset);
    }

    pub(super) fn keep_capabilities(&self) -> bool {
        self.securebits.load(Ordering::Relaxed).keep_capabilities()
    }

    pub(super) fn set_keep_capabilities(&self, keep_capabilities: bool) -> Result<()> {
        let current_bits = self.securebits();
        let stored_bits = if !keep_capabilities {
            current_bits - SecureBits::KEEP_CAPS
        } else {
            current_bits | SecureBits::KEEP_CAPS
        };

        self.securebits.try_store(stored_bits, Ordering::Relaxed)
    }

    //  ******* Secure Bits methods *******

    pub(super) fn securebits(&self) -> SecureBits {
        self.securebits.load(Ordering::Relaxed)
    }

    pub(super) fn set_securebits(&self, securebits: SecureBits) -> Result<()> {
        self.securebits.try_store(securebits, Ordering::Relaxed)
    }

    pub(super) fn no_new_privs(&self) -> bool {
        self.no_new_privs.load(Ordering::Relaxed)
    }

    pub(super) fn set_no_new_privs(&self) {
        self.no_new_privs.store(true, Ordering::Relaxed);
    }

    //  ******* execve() methods *******

    /// Calculates and validates credentials for `execve()`.
    pub(super) fn prepare_exec_cred(
        &self,
        file_capabilities: Option<FileCapabilities>,
        setuid: Option<Uid>,
        setgid: Option<Gid>,
    ) -> Result<ExecCred> {
        let no_new_privs = self.no_new_privs();
        let (setuid, setgid) = if no_new_privs {
            (None, None)
        } else {
            (setuid, setgid)
        };

        let new_euid = setuid.unwrap_or_else(|| self.euid());
        let new_egid = setgid.unwrap_or_else(|| self.egid());
        let id_changed = new_euid != self.euid()
            || (new_egid != self.fsgid() && !self.groups().contains(&new_egid));
        let (permitted, effective, ambient, file_effective) =
            self.calculate_capsets_for_exec(file_capabilities, no_new_privs, new_euid, id_changed)?;

        let ruid = self.ruid();
        let rgid = self.rgid();
        // Reference: <https://elixir.bootlin.com/linux/v7.1/source/security/commoncap.c#L1000>.
        let secure_exec = id_changed
            || new_euid != ruid
            || new_egid != rgid
            || (!ruid.is_root() && (file_effective || !ambient.contains(permitted)));

        Ok(ExecCred {
            ruid,
            new_euid,
            rgid,
            new_egid,
            secure_exec,
            honors_setid: setuid.is_some() || setgid.is_some(),
            permitted,
            effective,
            ambient,
        })
    }

    /// Applies previously computed credentials for `execve()`.
    pub(super) fn apply_exec_cred(&self, exec_cred: ExecCred) {
        self.set_resuid_unchecked(None, Some(exec_cred.new_euid), Some(exec_cred.new_euid));
        self.set_resgid_unchecked(None, Some(exec_cred.new_egid), Some(exec_cred.new_egid));

        self.set_permitted_capset(exec_cred.permitted);
        self.set_effective_capset(exec_cred.effective);
        self.ambient_capset
            .store(exec_cred.ambient, Ordering::Relaxed);
        self.securebits.clear_keep_caps_on_exec();
    }

    fn calculate_capsets_for_exec(
        &self,
        file_capabilities: Option<FileCapabilities>,
        no_new_privs: bool,
        new_euid: Uid,
        id_changed: bool,
    ) -> Result<(CapSet, CapSet, CapSet, bool)> {
        // Reference: The "Transformation of capabilities during execve()" section and
        // the "Capabilities and execution of programs by root" section in
        // <https://man7.org/linux/man-pages/man7/capabilities.7.html>.
        let has_file_capabilities = file_capabilities.is_some();

        let new_ambient = if has_file_capabilities || id_changed {
            CapSet::empty()
        } else {
            self.ambient_capset()
        };

        let mut file_permitted =
            file_capabilities.map_or(CapSet::empty(), FileCapabilities::permitted);
        let mut file_inheritable =
            file_capabilities.map_or(CapSet::empty(), FileCapabilities::inheritable);
        let mut file_effective =
            if file_capabilities.is_some_and(FileCapabilities::has_effective_flag) {
                CapSet::all()
            } else {
                CapSet::empty()
            };

        // When a file has capabilities and setuid changes a non-root user's effective UID to root,
        // Linux derives the capability sets only from the file's capability xattr; UID 0 does not
        // additionally grant full capability sets.
        let is_setuid_root = !self.ruid().is_root() && new_euid.is_root();
        if !self.securebits().no_root() && !(has_file_capabilities && is_setuid_root) {
            if self.ruid().is_root() || new_euid.is_root() {
                file_permitted = CapSet::all();
                file_inheritable = CapSet::all();
            }

            // Linux uses UID 0 to enable the effective capability set only when it is the
            // effective UID.
            if new_euid.is_root() {
                file_effective = CapSet::all();
            }
        }

        let candidate_permitted = (self.inheritable_capset() & file_inheritable)
            | (file_permitted & self.bounding_capset())
            | new_ambient;

        if file_capabilities.is_some_and(|file_capabilities| {
            file_capabilities.has_effective_flag()
                && !candidate_permitted.contains(file_capabilities.permitted())
        }) {
            return Err(errno!(
                EPERM,
                "the executable requests file capabilities outside the computed permitted set"
            ));
        }

        let new_permitted = if no_new_privs {
            candidate_permitted & self.permitted_capset()
        } else {
            candidate_permitted
        };
        let new_effective = (file_effective & new_permitted) | (!file_effective & new_ambient);

        Ok((
            new_permitted,
            new_effective,
            new_ambient,
            !file_effective.is_empty(),
        ))
    }
}

impl Clone for Credentials_ {
    fn clone(&self) -> Self {
        Self {
            ruid: self.ruid.clone(),
            euid: self.euid.clone(),
            suid: self.suid.clone(),
            fsuid: self.fsuid.clone(),
            rgid: self.rgid.clone(),
            egid: self.egid.clone(),
            sgid: self.sgid.clone(),
            fsgid: self.fsgid.clone(),
            supplementary_gids: RwLock::new(self.supplementary_gids.read().clone()),
            inheritable_capset: self.inheritable_capset.clone(),
            permitted_capset: self.permitted_capset.clone(),
            effective_capset: self.effective_capset.clone(),
            bounding_capset: self.bounding_capset.clone(),
            ambient_capset: self.ambient_capset.clone(),
            securebits: self.securebits.clone(),
            no_new_privs: AtomicBool::new(self.no_new_privs()),
        }
    }
}
