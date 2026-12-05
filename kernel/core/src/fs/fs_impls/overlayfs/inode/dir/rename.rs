// SPDX-License-Identifier: MPL-2.0

//! The rename recipe: the one namespace mutation this module owns, entered only
//! through [`OverlayInode::rename_impl`].
//!
//! A rename arrives as a request on the merged view, while every name it changes
//! lives in the upper alone. The source name may still be held by a lower layer
//! after the source leaves it, and the target name is one of three things:
//! nothing the merged view can see, a name an upper whiteout keeps negative, or a
//! visible object that this move overwrites or exchanges.
//!
//! Everything the move touches has to exist in the upper before the real rename
//! can express it, so the objects involved are promoted first and the rename then
//! runs on the upper alone. The upper has to hold the state the merged view
//! expects afterwards: an upper whiteout at the old name wherever a lower layer
//! would otherwise keep that name alive, a whiteout carried away from the target
//! name by the exchange that takes a name there, a redirect record that points a
//! moved object's new name back to the lower entries it left, an opaque record on
//! a moved pure-upper directory whose new name meets a lower directory, and an
//! opaque record on a pure-upper exchange target whose new name still meets the
//! lower entry the source leaves behind.
//!
//! A move that crosses parents or composes or rewrites a redirect record holds the
//! mount's rename lock throughout, so other such moves observe its record writes
//! and name binding changes as one step.

use crate::{
    fs::{
        fs_impls::overlayfs::{
            fs::mount::policy::MountPolicy,
            inode::{
                Lookup, NegativeLookup, OverlayInode, OverlayInodeLockGuard, OverlayXattrType,
                redirect::RedirectPath,
            },
        },
        vfs::{
            inode::{Inode, RenameMode},
            path::Dentry,
        },
    },
    prelude::*,
};

/// Records how the old name's visibility barrier is settled by the move, and what becomes of a
/// whiteout standing at the target name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WhiteoutAction {
    /// Sets no new barrier: no lower entry hides there, or the exchange keeps the name visible.
    None,
    /// Creates a fresh whiteout at the old name, hiding the lower entry the source leaves behind.
    Create,
    /// Exchanges the target's whiteout onto the old name, where it serves as the barrier.
    Exchange,
    /// Exchanges the target's whiteout onto the old name and deletes it: nothing hides below.
    ExchangeThenDelete,
}

impl WhiteoutAction {
    /// Returns how the move settles the old name's visibility barrier and the whiteout standing at
    /// the target name.
    fn for_rename(
        request: RenameMode,
        source: &OverlayInode,
        target: &RenameTarget,
        lower_layer_holds_old_name: bool,
    ) -> Self {
        // An explicit exchange keeps both names visible and needs no new barrier.
        if request == RenameMode::Exchange {
            return Self::None;
        }
        match target {
            RenameTarget::UpperWhiteout if lower_layer_holds_old_name => Self::Exchange,
            RenameTarget::UpperWhiteout if source.type_().is_directory() => {
                Self::ExchangeThenDelete
            }
            RenameTarget::UpperWhiteout => Self::None,
            RenameTarget::Absent | RenameTarget::Visible { .. } => {
                if lower_layer_holds_old_name {
                    Self::Create
                } else {
                    Self::None
                }
            }
        }
    }
}

/// Classifies the target name once for one move: the merged view's answer for that name
/// crossed with what the upper physically holds there.
enum RenameTarget {
    /// Applies where the name has no upper entry, a lower whiteout hiding it landing here too.
    Absent,
    /// Applies where an upper whiteout alone holds the name, invisible yet physically taken.
    UpperWhiteout,
    /// Applies where the name resolves in the merged view, to a directory or to anything else.
    Visible {
        /// Holds the object the name resolves to, which a move that overwrites this name displaces.
        inode: Arc<OverlayInode>,
    },
}

impl RenameTarget {
    /// Classifies the target name once: a handed-in inode is visible; otherwise the upper alone
    /// decides between absent and an upper whiteout.
    fn classify(
        parent: &OverlayInode,
        name: &str,
        inode: Option<Arc<OverlayInode>>,
    ) -> Result<Self> {
        if let Some(inode) = inode {
            return Ok(Self::Visible { inode });
        }
        let Some(upper) = parent.upper.get() else {
            return Ok(Self::Absent);
        };
        let child = match upper.dentry().as_dir_dentry_or_err()?.lookup_child(name) {
            Ok(child) => child,
            Err(err) if err.error() == Errno::ENOENT => return Ok(Self::Absent),
            Err(err) => return Err(err),
        };
        if parent.fs_arc().is_whiteout(&child)? {
            Ok(Self::UpperWhiteout)
        } else {
            Ok(Self::Absent)
        }
    }

    /// Returns the visible object, if this name resolves.
    fn inode(&self) -> Option<&Arc<OverlayInode>> {
        match self {
            Self::Visible { inode } => Some(inode),
            _ => None,
        }
    }

    /// Reports whether the name resolves to a visible object.
    fn is_visible(&self) -> bool {
        matches!(self, Self::Visible { .. })
    }

    /// Reports whether the name resolves to a directory.
    fn is_directory(&self) -> bool {
        self.inode()
            .is_some_and(|inode| inode.type_().is_directory())
    }

    /// Rechecks this classification under the rename locks.
    fn revalidate(&self, parent: &OverlayInode, name: &str) -> Result<bool> {
        let fresh = match parent.fs_arc().lookup(parent, name)? {
            Lookup::Positive(inode) => Self::Visible { inode },
            Lookup::Negative(NegativeLookup::Absent) => Self::Absent,
            Lookup::Negative(NegativeLookup::HiddenByWhiteout) => {
                Self::classify(parent, name, None)?
            }
        };
        Ok(match (self, fresh) {
            (Self::Visible { inode }, Self::Visible { inode: rebound }) => {
                Arc::ptr_eq(inode, &rebound)
            }
            (Self::Absent, Self::Absent) | (Self::UpperWhiteout, Self::UpperWhiteout) => true,
            _ => false,
        })
    }
}

/// Holds one rename's whole input, settled in a single pass before the lock set is taken.
struct RenameFacts<'x> {
    new_name: &'x str,
    old_parent: Arc<OverlayInode>,
    old_parent_dentry: Arc<Dentry>,
    new_parent: Arc<OverlayInode>,
    new_parent_dentry: &'x Dentry,
    source: Arc<OverlayInode>,
    source_dentry: &'x Dentry,
    target: RenameTarget,
    /// Holds the mode the real rename is issued with: the physical form of the caller's request.
    mode: RenameMode,
    whiteout: WhiteoutAction,
    /// The redirect the move writes on the source's upper entry, if any.
    source_redirect: Option<RedirectPath>,
    /// The redirect an exchange writes on the target's upper entry, if any.
    target_redirect: Option<RedirectPath>,
    /// Reports whether a lower layer holds the new name as a directory.
    lower_layer_holds_new_name_as_directory: bool,
    /// Reports whether the exchange must mark the target opaque.
    target_opaque_needed: bool,
}

impl OverlayInode {
    /// Serves as the rename entry the VFS calls: it freezes the facts of both names, decides the
    /// move they allow, and performs it.
    pub(in super::super) fn rename_impl(
        &self,
        old_child_dentry: &Dentry,
        new_dir_dentry: &Dentry,
        new_name: &str,
        replaced_inode: Option<&Arc<dyn Inode>>,
        mode: RenameMode,
    ) -> Result<()> {
        let fs = self.fs_arc();
        let _renames_guard = if RenameFacts::needs_rename_serialization(
            self,
            old_child_dentry,
            new_dir_dentry,
            replaced_inode,
            mode,
        ) {
            Some(fs.lock_renames())
        } else {
            None
        };
        let facts = RenameFacts::classify(
            self.self_arc(),
            old_child_dentry,
            new_dir_dentry,
            new_name,
            replaced_inode,
            mode,
        )?;
        facts.probe_target_empty_early()?;

        facts.promote_members()?;
        let Some(mut locks) = RenameLocks::acquire(&facts)? else {
            return Err(errno!(ESTALE));
        };

        facts.sweep_replaced_whiteouts_if_needed(&mut locks)?;
        facts.set_redirect_marker_if_needed()?;
        facts.set_opaque_marker_if_needed(&mut locks)?;
        facts.set_impure_marker_if_needed()?;
        facts.commit(&mut locks)
    }

    /// Reports whether this directory is merged, i.e. backed by a lower layer.
    fn is_merged_directory(&self) -> bool {
        self.type_().is_directory() && !self.lowers.is_empty()
    }

    /// Reports whether this regular file still takes its data from a lower layer.
    fn is_metacopy_pending_file(&self) -> bool {
        self.type_().is_regular_file() && (self.upper.get().is_none() || !self.has_upper_data())
    }

    /// Reports whether this directory exists only in the upper layer.
    fn is_pure_upper_directory(&self) -> bool {
        self.type_().is_directory() && self.lowers.is_empty()
    }

    /// Reports whether moving this object must write a redirect record.
    fn needs_redirect_record(&self, policy: &MountPolicy) -> bool {
        self.is_merged_directory()
            || (self.is_metacopy_pending_file() && policy.can_create_metacopy())
    }
}

impl<'x> RenameFacts<'x> {
    /// Returns whether one move must hold the mount's rename lock.
    ///
    /// It crosses parents, or composes or rewrites a redirect record other composers must
    /// observe as one step.
    fn needs_rename_serialization(
        old_parent: &OverlayInode,
        source_dentry: &Dentry,
        new_dir_dentry: &Dentry,
        replaced_inode: Option<&Arc<dyn Inode>>,
        mode: RenameMode,
    ) -> bool {
        let Some(new_parent) = new_dir_dentry.inode().downcast_ref::<OverlayInode>() else {
            return false;
        };
        let fs = old_parent.fs_arc();
        let policy = fs.policy();
        let source = source_dentry.inode().downcast_ref::<OverlayInode>();
        let target = replaced_inode.and_then(|inode| inode.downcast_ref::<OverlayInode>());
        if !old_parent.same_directory_as(new_parent) {
            return true;
        }
        if policy.can_create_redirects()
            && (source.is_some_and(|inode| inode.is_merged_directory())
                || (mode == RenameMode::Exchange
                    && target.is_some_and(|inode| inode.is_merged_directory())))
        {
            return true;
        }
        // The explicit lower guard is the deliberate asymmetry with the redirect
        // predicate: serialization runs before classification and keeps the
        // baseline file guard byte-for-byte; do not fold this into
        // `needs_redirect_record`.
        policy.can_create_metacopy()
            && (source
                .is_some_and(|inode| !inode.lowers.is_empty() && inode.is_metacopy_pending_file())
                || (mode == RenameMode::Exchange
                    && target.is_some_and(|inode| {
                        !inode.lowers.is_empty() && inode.is_metacopy_pending_file()
                    })))
    }

    /// Builds the facts of one rename — the target name classified once and the two answers the
    /// lower layers give — together with the plan they decide.
    fn classify(
        old_parent: Arc<OverlayInode>,
        old_child_dentry: &'x Dentry,
        new_dir_dentry: &'x Dentry,
        new_name: &'x str,
        replaced_inode: Option<&'x Arc<dyn Inode>>,
        request: RenameMode,
    ) -> Result<Self> {
        let old_parent_dentry = old_child_dentry
            .parent()
            .expect("the renamed child has no parent dentry");
        let source = Arc::downcast::<OverlayInode>(old_child_dentry.inode().clone())
            .expect("the rename source is not an overlay inode");
        let new_parent = Arc::downcast::<OverlayInode>(new_dir_dentry.inode().clone())
            .expect("the rename target parent is not an overlay inode");
        let fs = old_parent.fs_arc();
        let handed_inode = replaced_inode.map(|inode| {
            Arc::downcast::<OverlayInode>((*inode).clone())
                .expect("the rename target is not an overlay inode")
        });
        let target = RenameTarget::classify(&new_parent, new_name, handed_inode)?;

        let source_name = old_child_dentry.name();
        // An unanswerable probe counts as a hit, so the rename never acts on an unknown.
        let lower_layer_holds_old_name = match old_parent.lower_entry(&source_name) {
            Ok(found) => found.is_some(),
            Err(_) => true,
        };
        let lower_layer_holds_new_name_as_directory = match new_parent.lower_entry(new_name) {
            Ok(found) => found.is_some_and(|type_| type_.is_directory()),
            Err(_) => true,
        };
        // One snapshot: the same two answers feed the prefix refusals and the
        // redirect-record step, so a concurrent copy-up cannot split them.
        let source_needs_redirect = source.needs_redirect_record(fs.policy());
        let target_needs_redirect = request == RenameMode::Exchange
            && target
                .inode()
                .is_some_and(|inode| inode.needs_redirect_record(fs.policy()));
        let is_redirect_needed = source_needs_redirect || target_needs_redirect;
        if is_redirect_needed {
            if !fs.policy().can_create_redirects() {
                return Err(errno!(
                    EXDEV,
                    "the overlay rename of a lower-backed or merged directory requires \
                     redirect_dir=on"
                ));
            }
            if !fs.policy().can_store_private_xattr() {
                return Err(errno!(
                    EXDEV,
                    "the upper filesystem cannot store the redirect record required for the rename"
                ));
            }
        }
        let target_opaque_needed = request == RenameMode::Exchange
            && target
                .inode()
                .is_some_and(|inode| inode.is_pure_upper_directory())
            && lower_layer_holds_old_name;
        let (mode, whiteout) = Self::decide_rename_plan(
            request,
            &source,
            &target,
            lower_layer_holds_old_name,
            lower_layer_holds_new_name_as_directory,
            target_opaque_needed,
            fs.policy(),
        )?;

        let (source_redirect, target_redirect) =
            if is_redirect_needed && fs.policy().can_create_redirects() {
                let is_cross_parent = !old_parent.same_directory_as(&new_parent);
                // Each entry runs only for the object this move actually rewrites, so a move that
                // needs no record for one side performs no lower metadata read for it.
                let source_redirect = if source_needs_redirect {
                    source.redirect_for_rename(
                        &fs,
                        &source_name,
                        &old_parent_dentry,
                        is_cross_parent,
                    )?
                } else {
                    None
                };
                let target_redirect = match &target {
                    RenameTarget::Visible { inode } if target_needs_redirect => {
                        inode.redirect_for_rename(&fs, new_name, new_dir_dentry, is_cross_parent)?
                    }
                    _ => None,
                };
                (source_redirect, target_redirect)
            } else {
                (None, None)
            };

        Ok(Self {
            new_name,
            old_parent,
            old_parent_dentry,
            new_parent,
            new_parent_dentry: new_dir_dentry,
            source,
            source_dentry: old_child_dentry,
            target,
            mode,
            whiteout,
            source_redirect,
            target_redirect,
            lower_layer_holds_new_name_as_directory,
            target_opaque_needed,
        })
    }

    /// Decides the rename plan the facts allow: the refusals taken before the per-inode lock set is
    /// acquired, the mode the real rename is issued with, and the old name's whiteout verdict.
    fn decide_rename_plan(
        request: RenameMode,
        source: &OverlayInode,
        target: &RenameTarget,
        lower_layer_holds_old_name: bool,
        lower_layer_holds_new_name_as_directory: bool,
        target_opaque_needed: bool,
        policy: &MountPolicy,
    ) -> Result<(RenameMode, WhiteoutAction)> {
        let source_is_dir = source.type_().is_directory();

        // Gates 1-2 (the redirect-capability prefix) are inline in `classify`
        // immediately before this call; the frozen order continues here with
        // gate 3.
        if target_opaque_needed && !policy.can_store_private_xattr() {
            return Err(errno!(
                EXDEV,
                "the upper filesystem cannot store the opaque marker required for the exchange"
            ));
        }
        if request != RenameMode::Exchange
            && source_is_dir
            && target.is_visible()
            && !target.is_directory()
        {
            return Err(errno!(
                ENOTDIR,
                "a directory cannot be renamed onto a non-directory name"
            ));
        }
        if request != RenameMode::Exchange
            && !source_is_dir
            && target.is_visible()
            && target.is_directory()
        {
            return Err(errno!(
                EISDIR,
                "a non-directory cannot be renamed onto a directory name"
            ));
        }
        if request == RenameMode::NoReplace && target.is_visible() {
            return Err(errno!(
                EEXIST,
                "the rename target already exists and is visible"
            ));
        }

        let target_whiteout_is_swapped = matches!(target, RenameTarget::UpperWhiteout)
            && (source_is_dir || lower_layer_holds_old_name);
        let mode = if request == RenameMode::Exchange || target_whiteout_is_swapped {
            RenameMode::Exchange
        } else {
            RenameMode::Replace
        };
        let whiteout =
            WhiteoutAction::for_rename(request, source, target, lower_layer_holds_old_name);

        if whiteout == WhiteoutAction::Create && !policy.can_express_whiteout() {
            return Err(errno!(
                EOPNOTSUPP,
                "the upper filesystem supports no whiteout form; the rename cannot publish one"
            ));
        }
        if source_is_dir
            && lower_layer_holds_new_name_as_directory
            && !policy.can_store_private_xattr()
        {
            return Err(errno!(
                EOPNOTSUPP,
                "the upper filesystem cannot store the opaque marker required for a rename"
            ));
        }
        Ok((mode, whiteout))
    }

    /// Returns the emptiness verdict taken before the lock set: a directory source replacing a
    /// visible directory must find it empty, the only gate when the target has no upper entry.
    fn probe_target_empty_early(&self) -> Result<()> {
        if !self.needs_empty_check() {
            return Ok(());
        }
        let Some(inode) = self.target.inode() else {
            return Ok(());
        };
        let target_guard = inode.lock();
        if inode.is_empty_dir(&target_guard)? {
            return Ok(());
        }
        Err(errno!(
            ENOTEMPTY,
            "the overlay rename target directory is not empty",
        ))
    }

    /// Promotes the objects this move will touch — both parents, the source, and an exchange's
    /// target without an upper.
    ///
    /// The real rename can be expressed on the upper alone.
    fn promote_members(&self) -> Result<()> {
        self.old_parent
            .writable_meta_object(&self.old_parent_dentry)?;
        self.new_parent
            .writable_meta_object(self.new_parent_dentry)?;
        self.source.writable_meta_object(self.source_dentry)?;
        let Some(inode) = self.target.inode() else {
            return Ok(());
        };
        if self.mode != RenameMode::Exchange || inode.upper.get().is_some() {
            return Ok(());
        }
        let fs = self.old_parent.fs_arc();
        fs.promote_rename_target(&self.new_parent, inode, self.new_name)?;
        Ok(())
    }

    /// Clears the whiteout residue out of the upper directory this move replaces.
    fn sweep_replaced_whiteouts_if_needed(&self, _locks: &mut RenameLocks<'_>) -> Result<()> {
        if self.mode == RenameMode::Exchange {
            return Ok(());
        }
        let Some(inode) = self.target.inode() else {
            return Ok(());
        };
        if !inode.type_().is_directory() {
            return Ok(());
        }
        let Some(target_upper_dir) = inode.upper.get() else {
            return Ok(());
        };
        self.old_parent
            .fs_arc()
            .sweep_whiteouts(target_upper_dir.dentry())
    }

    /// Writes the redirect records this move publishes before the real rename.
    fn set_redirect_marker_if_needed(&self) -> Result<()> {
        let fs = self.old_parent.fs_arc();
        let namespace = fs.policy().xattr_namespace();
        if let Some(value) = &self.source_redirect {
            let source_upper = self.source.writable_upper();
            OverlayXattrType::Redirect
                .set_value_on(
                    source_upper.dentry(),
                    namespace,
                    Some(value.value().as_bytes()),
                )
                .map_err(|_| {
                    errno!(
                        EXDEV,
                        "the overlay failed to write the redirect record required for the rename"
                    )
                })?;
        }
        if let Some(value) = &self.target_redirect
            && let Some(inode) = self.target.inode()
        {
            let target_upper = inode.writable_upper();
            OverlayXattrType::Redirect
                .set_value_on(
                    target_upper.dentry(),
                    namespace,
                    Some(value.value().as_bytes()),
                )
                .map_err(|_| {
                    errno!(
                        EXDEV,
                        "the overlay failed to write the redirect record required for the rename"
                    )
                })?;
        }
        Ok(())
    }

    /// Writes the opaque records this move publishes before the real rename.
    fn set_opaque_marker_if_needed(&self, _locks: &mut RenameLocks<'_>) -> Result<()> {
        let source_opaque_needed = self.needs_opaque();
        // The same predicate as `decide_rename_plan`'s opaque gate: both read the
        // fact frozen in `classify`; neither site may re-probe the lower.
        let target_opaque_needed = self.target_opaque_needed;
        if !source_opaque_needed && !target_opaque_needed {
            return Ok(());
        }

        let fs = self.old_parent.fs_arc();
        let namespace = fs.policy().xattr_namespace();
        if source_opaque_needed {
            let source_upper = self.source.writable_upper();
            OverlayXattrType::Opaque.set_value_on(source_upper.dentry(), namespace, None)?;
        }
        if target_opaque_needed {
            let Some(inode) = self.target.inode() else {
                unreachable!("the target opaque predicate accepts a visible exchange target only");
            };
            let target_upper = inode.writable_upper();
            OverlayXattrType::Opaque
                .set_value_on(target_upper.dentry(), namespace, None)
                .map_err(|_| {
                    errno!(
                        EXDEV,
                        "the overlay failed to write the opaque marker required for the exchange"
                    )
                })?;
        }
        Ok(())
    }

    /// Writes the impure record on the new parent from either origin direction — the source's own
    /// or, for an exchange, the target's.
    ///
    /// A failure here still stops the move before it commits.
    fn set_impure_marker_if_needed(&self) -> Result<()> {
        if !self.is_cross_parent() {
            return Ok(());
        }
        let fs = self.old_parent.fs_arc();
        let source_has_origin = fs
            .origin_of(self.source.writable_upper().dentry())
            .is_some();
        let target_has_origin = self.mode == RenameMode::Exchange
            && self
                .target
                .inode()
                .is_some_and(|inode| fs.origin_of(inode.writable_upper().dentry()).is_some());
        if !source_has_origin && !target_has_origin {
            return Ok(());
        }
        if !fs.policy().can_store_private_xattr() {
            return Err(errno!(
                EOPNOTSUPP,
                "the upper filesystem cannot store the impure marker required for a rename"
            ));
        }
        let namespace = fs.policy().xattr_namespace();
        let new_parent_upper = self.new_parent.writable_upper().dentry();
        if OverlayXattrType::Impure.is_positive_on(new_parent_upper, namespace)? {
            return Ok(());
        }
        OverlayXattrType::Impure.set_value_on(new_parent_upper, namespace, None)
    }

    /// Commits the move: the real rename in the upper, then the old name's whiteout action.
    ///
    /// The consequences the rename already fixed — the displaced target's latch and each parent's
    /// snapshot drop — hold whether or not the whiteout step succeeded; its error is reported, not
    /// rolled back.
    fn commit(&self, locks: &mut RenameLocks<'_>) -> Result<()> {
        let old_name = self.source_dentry.name();
        let upper_parent = self.old_parent.writable_upper().dentry();
        let new_upper_parent = self.new_parent.writable_upper().dentry();
        upper_parent.as_dir_dentry_or_err()?.rename(
            &old_name,
            &new_upper_parent.as_dir_dentry_or_err()?,
            self.new_name,
            self.mode,
        )?;

        let fs = self.old_parent.fs_arc();
        let outcome = match self.whiteout {
            WhiteoutAction::None | WhiteoutAction::Exchange => Ok(()),
            WhiteoutAction::Create => fs.publish_whiteout(upper_parent, &old_name, None),
            WhiteoutAction::ExchangeThenDelete => fs.remove_whiteout(upper_parent, &old_name),
        };

        if self.mode == RenameMode::Replace
            && let Some(inode) = self.target.inode()
        {
            inode.mark_name_taken();
        }
        *locks.old_parent_guard = None;
        if let Some(new_parent_guard) = locks.new_parent_guard.as_deref_mut() {
            *new_parent_guard = None;
        }
        outcome
    }

    /// Rechecks both name bindings under the rename lock set.
    fn revalidate(&self) -> Result<bool> {
        let fs = self.old_parent.fs_arc();
        let source_is_fresh = match fs.lookup(&self.old_parent, &self.source_dentry.name())? {
            Lookup::Positive(rebound) => Arc::ptr_eq(&rebound, &self.source),
            Lookup::Negative(_) => false,
        };
        let target_is_fresh = self.target.revalidate(&self.new_parent, self.new_name)?;
        Ok(source_is_fresh && target_is_fresh)
    }

    fn source_is_dir(&self) -> bool {
        self.source.type_().is_directory()
    }

    fn is_cross_parent(&self) -> bool {
        !self.old_parent.same_directory_as(&self.new_parent)
    }

    fn needs_empty_check(&self) -> bool {
        self.mode != RenameMode::Exchange && self.source_is_dir() && self.target.is_directory()
    }

    fn needs_opaque(&self) -> bool {
        self.source.is_pure_upper_directory() && self.lower_layer_holds_new_name_as_directory
    }
}

/// Records the role a member plays in the lock set.
///
/// It makes the set readable by role and derives its key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LockRole {
    OldParent,
    NewParent,
    Target,
}

/// Holds the lock set of one rename: both parents, plus the target of an overwrite, taken in one
/// pass in ascending `(depth, address)` order, handed to a step inside it as a token, not a guard.
struct RenameLocks<'a> {
    old_parent_guard: OverlayInodeLockGuard<'a>,
    new_parent_guard: Option<OverlayInodeLockGuard<'a>>,
    #[expect(
        dead_code,
        reason = "the guard is held so the overwritten target is latched under its own lock"
    )]
    target_guard: Option<OverlayInodeLockGuard<'a>>,
}

impl<'a> RenameLocks<'a> {
    /// Counts the dcache parent steps from this dentry to the mount root.
    fn dentry_depth(dentry: &Dentry) -> usize {
        let mut depth = 0;
        let mut current = dentry.parent();
        while let Some(parent) = current {
            depth += 1;
            current = parent.parent();
        }
        depth
    }

    /// Returns the three lock roles in ascending `(depth, address)` order; absent roles carry the
    /// `(usize::MAX, usize::MAX)` sentinel and sort last.
    fn lock_order(
        old_parent_key: (usize, usize),
        new_parent_key: Option<(usize, usize)>,
        target_key: Option<(usize, usize)>,
    ) -> [LockRole; 3] {
        let mut ordered = [
            (old_parent_key, LockRole::OldParent),
            (
                new_parent_key.unwrap_or((usize::MAX, usize::MAX)),
                LockRole::NewParent,
            ),
            (
                target_key.unwrap_or((usize::MAX, usize::MAX)),
                LockRole::Target,
            ),
        ];
        for index in 1..ordered.len() {
            let mut position = index;
            while position > 0 && ordered[position - 1].0 > ordered[position].0 {
                ordered.swap(position - 1, position);
                position -= 1;
            }
        }
        ordered.map(|(_, role)| role)
    }

    /// Takes the lock set in ascending key order, then re-checks both name bindings under it.
    ///
    /// The facts predate the set, so `Ok(None)` is stale and the caller answers `ESTALE`.
    fn acquire(facts: &'a RenameFacts<'_>) -> Result<Option<Self>> {
        let same_parent = Arc::ptr_eq(&facts.old_parent, &facts.new_parent);
        let target_member = facts
            .target
            .inode()
            .filter(|_| facts.mode == RenameMode::Replace)
            .map(|inode| inode.as_ref());

        let old_parent_depth = Self::dentry_depth(&facts.old_parent_dentry);
        let new_parent_depth = Self::dentry_depth(facts.new_parent_dentry);
        let old_parent_key = (
            old_parent_depth,
            core::ptr::from_ref(facts.old_parent.as_ref()) as usize,
        );
        let new_parent_key = (!same_parent).then(|| {
            (
                new_parent_depth,
                core::ptr::from_ref(facts.new_parent.as_ref()) as usize,
            )
        });
        let target_key = target_member
            .map(|object| (new_parent_depth + 1, core::ptr::from_ref(object) as usize));
        let ordered = Self::lock_order(old_parent_key, new_parent_key, target_key);

        let mut old_parent_guard = None;
        let mut new_parent_guard = None;
        let mut target_guard = None;
        for role in ordered {
            match role {
                LockRole::OldParent => old_parent_guard = Some(facts.old_parent.lock()),
                LockRole::NewParent => {
                    if !same_parent {
                        new_parent_guard = Some(facts.new_parent.lock());
                    }
                }
                LockRole::Target => {
                    if let Some(object) = target_member {
                        target_guard = Some(object.lock());
                    }
                }
            }
        }
        let Some(old_parent_guard) = old_parent_guard else {
            unreachable!("the rename lock set always holds the old parent");
        };

        if !facts.revalidate()? {
            return Ok(None);
        }

        Ok(Some(Self {
            old_parent_guard,
            new_parent_guard,
            target_guard,
        }))
    }
}
