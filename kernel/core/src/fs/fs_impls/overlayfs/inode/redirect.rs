// SPDX-License-Identifier: MPL-2.0

//! The redirect record: its codec, the per-inode accessor, and the value a move must record.
//!
//! A redirect names the lower entry an upper entry's content lives under. [`read_redirect`] is the
//! single reader; [`OverlayInode::redirect_record`] applies it to the receiver's own upper entry,
//! and the two operation entries [`OverlayInode::redirect_for_rename`] and
//! [`OverlayInode::redirect_for_link`] compose the value a move or a link writes. A value is a
//! [`RedirectPath`], which carries the form it was written in. A rename decides the form from the
//! move itself; a link always writes the absolute form, because both of its names share one record.

use super::{OverlayInode, xattr::OverlayXattrType};
use crate::{
    fs::{
        fs_impls::overlayfs::fs::OverlayFs,
        vfs::{inode::Inode, path::Dentry, xattr::XattrNamespace},
    },
    prelude::*,
};

/// The redirect value limit in bytes, excluding any terminating NUL.
const REDIRECT_MAX_BYTES: usize = 256;

/// A validated redirect value together with the form it was written in.
///
/// The payload holds the value exactly as it appears in the record: an absolute value starts with
/// `/`.
pub(super) enum RedirectPath {
    /// The object's name in the lower layer.
    Relative(String),
    /// The object's path from the overlay root.
    Absolute(String),
}

impl RedirectPath {
    /// Returns the value exactly as it appears in the record.
    pub(super) fn value(&self) -> &str {
        match self {
            Self::Relative(value) | Self::Absolute(value) => value,
        }
    }
}

/// Returns the validated redirect value on `real_dentry`, or `None` when the record is absent or
/// zero-length.
pub(super) fn read_redirect(
    real_dentry: &Dentry,
    namespace: XattrNamespace,
) -> Result<Option<RedirectPath>> {
    let mut value = [0u8; REDIRECT_MAX_BYTES + 1];
    let written =
        match OverlayXattrType::Redirect.get_value_from(real_dentry, namespace, &mut value) {
            Ok(written) => written,
            Err(err) if matches!(err.error(), Errno::ENODATA | Errno::EOPNOTSUPP) => {
                return Ok(None);
            }
            Err(err) if err.error() == Errno::ERANGE => {
                return Err(errno!(EINVAL, "the redirect record is too long"));
            }
            Err(err) => return Err(err),
        };
    if written == 0 {
        return Ok(None);
    }
    if written > REDIRECT_MAX_BYTES {
        return Err(errno!(EINVAL, "the redirect record is too long"));
    }
    let value = decode_redirect(&value[..written])?;
    Ok(Some(value))
}

/// Decodes one redirect record value, returning it with the form it was written in.
fn decode_redirect(value: &[u8]) -> Result<RedirectPath> {
    if value.contains(&0) {
        return Err(errno!(EINVAL, "the redirect record contains a NUL byte"));
    }
    let Ok(value) = core::str::from_utf8(value) else {
        return Err(errno!(EINVAL, "the redirect record is not valid UTF-8"));
    };
    if let Some(absolute_path) = value.strip_prefix('/') {
        if absolute_path.is_empty() || absolute_path.ends_with('/') {
            return Err(errno!(EINVAL, "the absolute redirect path is malformed"));
        }
        if absolute_path
            .split('/')
            .any(|component| component.is_empty() || component == "." || component == "..")
        {
            return Err(errno!(EINVAL, "the absolute redirect path is malformed"));
        }
        return Ok(RedirectPath::Absolute(String::from(value)));
    }
    if value.contains('/') || value == "." || value == ".." {
        return Err(errno!(EINVAL, "the relative redirect name is malformed"));
    }
    Ok(RedirectPath::Relative(String::from(value)))
}

impl OverlayInode {
    /// Returns the redirect value a rename of this object must record, or `None` when the
    /// existing record already satisfies the move.
    ///
    /// `is_cross_parent` is a fact about the move, not a form selector: this entry is the only
    /// place that turns that fact and the object's lower links into the form it records.
    pub(super) fn redirect_for_rename(
        &self,
        fs: &OverlayFs,
        name: &str,
        parent_dentry: &Dentry,
        is_cross_parent: bool,
    ) -> Result<Option<RedirectPath>> {
        let own_record = self.redirect_record(fs.policy().xattr_namespace())?;
        // An absolute record already names the object from the overlay root, so it serves a
        // same-parent and a cross-parent move alike. Reuse it before any lower metadata read, so
        // a failing probe cannot reject the move.
        if let Some(RedirectPath::Absolute(_)) = &own_record {
            return Ok(None);
        }
        // A cross-parent move decides the form on its own, so the probe is short-circuited.
        let is_absolute = is_cross_parent || self.is_lower_hard_linked()?;
        if !is_absolute {
            if let Some(RedirectPath::Relative(_)) = &own_record {
                return Ok(None);
            }
            return Ok(Some(Self::redirect_relative(name)?));
        }
        Ok(Some(Self::redirect_absolute(
            fs,
            own_record.as_ref(),
            name,
            parent_dentry,
        )?))
    }

    /// Returns the redirect value a link of this object must record, or `None` when the
    /// existing record already satisfies it.
    ///
    /// A link always writes the absolute form: both names of one hard-linked object share the
    /// record, so the value must be the object's path from the overlay root.
    pub(super) fn redirect_for_link(
        &self,
        fs: &OverlayFs,
        name: &str,
        parent_dentry: &Dentry,
    ) -> Result<Option<RedirectPath>> {
        let own_record = self.redirect_record(fs.policy().xattr_namespace())?;
        if let Some(RedirectPath::Absolute(_)) = &own_record {
            return Ok(None);
        }
        Ok(Some(Self::redirect_absolute(
            fs,
            own_record.as_ref(),
            name,
            parent_dentry,
        )?))
    }

    /// Returns whether the object's metadata lower entry has more than one hard link.
    ///
    /// A directory never probes, and an object without a lower entry has nothing to probe.
    fn is_lower_hard_linked(&self) -> Result<bool> {
        if self.type_().is_directory() {
            return Ok(false);
        }
        let Some(lower) = self.lowers.first() else {
            return Ok(false);
        };
        Ok(lower.real_inode().metadata()?.nr_hard_links > 1)
    }

    /// Builds the relative value one same-parent move records.
    fn redirect_relative(name: &str) -> Result<RedirectPath> {
        if name.len() > REDIRECT_MAX_BYTES {
            return Err(errno!(
                EXDEV,
                "the redirect path for the moved object exceeds the 256-byte limit"
            ));
        }
        Ok(RedirectPath::Relative(String::from(name)))
    }

    /// Builds the absolute value one move records, from the receiver's already-read record.
    ///
    /// The value is the object's path from the overlay root, with each level's redirect replacing
    /// that level's disk name when one exists.
    fn redirect_absolute(
        fs: &OverlayFs,
        own_record: Option<&RedirectPath>,
        name: &str,
        parent_dentry: &Dentry,
    ) -> Result<RedirectPath> {
        let namespace = fs.policy().xattr_namespace();
        let first_component = own_record.map_or(name, RedirectPath::value);
        let mut components = vec![String::from(first_component)];
        let mut prefix: Option<String> = None;

        let mut owned_ancestor: Option<Arc<Dentry>>;
        let mut ancestor: Option<&Dentry> = Some(parent_dentry);
        while prefix.is_none() {
            let Some(dentry) = ancestor else {
                break;
            };
            let Some(parent) = dentry.parent() else {
                // The overlay root's name is not part of the value.
                break;
            };
            let ancestor_inode = dentry
                .inode()
                .downcast_ref::<OverlayInode>()
                .ok_or_else(|| errno!(EIO, "the redirect path left the overlay namespace"))?;
            let record = ancestor_inode.redirect_record(namespace)?;
            let disk_name = dentry.name();
            match record {
                Some(RedirectPath::Absolute(value)) => {
                    prefix = Some(value);
                    break;
                }
                Some(RedirectPath::Relative(value)) => components.push(value),
                None => components.push(disk_name),
            }
            owned_ancestor = Some(parent);
            ancestor = owned_ancestor.as_deref();
        }

        let mut value = prefix.unwrap_or_default();
        for component in components.iter().rev() {
            let added = component.len().checked_add(1).ok_or_else(|| {
                errno!(
                    EXDEV,
                    "the redirect path for the moved object exceeds the 256-byte limit"
                )
            })?;
            let new_len = value.len().checked_add(added).ok_or_else(|| {
                errno!(
                    EXDEV,
                    "the redirect path for the moved object exceeds the 256-byte limit"
                )
            })?;
            if new_len > REDIRECT_MAX_BYTES {
                return Err(errno!(
                    EXDEV,
                    "the redirect path for the moved object exceeds the 256-byte limit"
                ));
            }
            value.push('/');
            value.push_str(component);
        }
        Ok(RedirectPath::Absolute(value))
    }

    /// Returns this object's redirect record, read from its upper entry alone.
    fn redirect_record(&self, namespace: XattrNamespace) -> Result<Option<RedirectPath>> {
        let Some(upper) = self.upper.get() else {
            return Ok(None);
        };
        read_redirect(upper.dentry(), namespace)
    }
}
