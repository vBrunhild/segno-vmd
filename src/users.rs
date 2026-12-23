use std::fmt;

use serde::Serialize;

/// systemd uses no ID in this range.
const FIRST_VM_USER_ID: u32 = 0x7000_0000;
const LAST_VM_USER_ID: u32 = 0x7FFD_FFFF;

const _: () = assert!(FIRST_VM_USER_ID + (u16::MAX as u32) <= LAST_VM_USER_ID);

/// Never a VM user, or an escaped guest could control all VMs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ClientUserId(u32);

impl ClientUserId {
    pub fn find(passwd: &str, name: &str) -> Result<Self, RefusedUser> {
        let id = passwd
            .lines()
            .find_map(|line| user_id_in_line(line, name))
            .ok_or(RefusedUser::Unknown)?;

        Self::new(id)
    }

    const fn new(id: u32) -> Result<Self, RefusedUser> {
        match id {
            0 => Err(RefusedUser::Root),
            FIRST_VM_USER_ID..=LAST_VM_USER_ID => Err(RefusedUser::VmUser),
            _ => Ok(Self(id)),
        }
    }

    pub const fn as_raw(self) -> u32 {
        self.0
    }
}

fn user_id_in_line(line: &str, name: &str) -> Option<u32> {
    let mut fields = line.split(':');

    if fields.next() != Some(name) {
        return None;
    }

    let _password = fields.next();

    // The C library also skips a line with a bad ID.
    fields.next()?.parse().ok()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RefusedUser {
    Unknown,
    Root,
    VmUser,
}

impl fmt::Display for RefusedUser {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unknown => "unknown user",
            Self::Root => "the user must not be root",
            Self::VmUser => "the user ID is in the range of the VMs",
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Slot(u16);

impl Slot {
    pub const fn new(number: u16) -> Self {
        Self(number)
    }

    pub const fn user_id(self) -> VmUserId {
        VmUserId(FIRST_VM_USER_ID + self.0 as u32)
    }
}

impl fmt::Display for Slot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// The group of the VM has the same ID.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct VmUserId(u32);

impl VmUserId {
    pub const fn as_raw(self) -> u32 {
        self.0
    }
}

impl fmt::Display for VmUserId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_client_is_found_in_passwd() {
        let passwd = "root:x:0:0::/root:/bin/sh\nsegno:x:1000:100::/home/segno:/bin/sh\n";

        assert_eq!(ClientUserId::find(passwd, "segno"), Ok(ClientUserId(1000)));
        assert_eq!(ClientUserId::find(passwd, "seg"), Err(RefusedUser::Unknown));
        assert_eq!(ClientUserId::find(passwd, "root"), Err(RefusedUser::Root));
    }

    #[test]
    fn the_client_is_not_a_vm_user() {
        assert!(ClientUserId::new(FIRST_VM_USER_ID - 1).is_ok());
        assert!(ClientUserId::new(LAST_VM_USER_ID + 1).is_ok());

        for id in [FIRST_VM_USER_ID, LAST_VM_USER_ID] {
            assert_eq!(ClientUserId::new(id), Err(RefusedUser::VmUser));
        }
    }

    #[test]
    fn a_slot_decides_the_user_id() {
        assert_eq!(Slot::new(0).user_id().as_raw(), 0x7000_0000);
        assert_eq!(Slot::new(1).user_id().as_raw(), 0x7000_0001);
        assert_eq!(Slot::new(u16::MAX).user_id().as_raw(), 0x7000_FFFF);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn different_slots_have_different_user_ids() {
        let first: Slot = kani::any();
        let second: Slot = kani::any();
        kani::assume(first != second);

        assert_ne!(first.user_id(), second.user_id());
    }

    #[kani::proof]
    fn a_vm_user_is_in_the_vm_range_and_not_root() {
        let slot: Slot = kani::any();
        let id = slot.user_id().as_raw();

        assert_ne!(id, 0);
        assert!((FIRST_VM_USER_ID..=LAST_VM_USER_ID).contains(&id));
    }

    #[kani::proof]
    fn an_accepted_client_is_not_root_and_not_a_vm_user() {
        let slot: Slot = kani::any();

        if let Ok(client) = ClientUserId::new(kani::any()) {
            assert_ne!(client.as_raw(), 0);
            assert_ne!(client.as_raw(), slot.user_id().as_raw());
        }
    }
}
