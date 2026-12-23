//! Which VM IDs and slots are in use.

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::names::VmId;
use crate::users::Slot;

pub struct Registry {
    max: NonZeroU16,
    occupied: Mutex<BTreeMap<VmId, Occupancy>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Occupancy {
    Running(Slot),
    Deleting,
}

#[derive(PartialEq, Eq, Debug)]
pub enum ReserveError {
    InUse,
    LimitReached,
}

#[derive(PartialEq, Eq, Debug)]
pub struct VmInUse;

impl Registry {
    pub const fn new(max: NonZeroU16) -> Self {
        Self {
            max,
            occupied: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn reserve(self: &Arc<Self>, vm: &VmId) -> Result<Reservation, ReserveError> {
        let mut occupied = self.lock();

        if occupied.contains_key(vm) {
            return Err(ReserveError::InUse);
        }

        let slot = lowest_free_slot(&occupied, self.max).ok_or(ReserveError::LimitReached)?;
        occupied.insert(vm.clone(), Occupancy::Running(slot));
        drop(occupied);

        Ok(Reservation {
            registry: Arc::clone(self),
            vm: vm.clone(),
            slot,
            release: Release::OnDrop,
        })
    }

    pub fn claim_deletion(self: &Arc<Self>, vm: &VmId) -> Result<DeletionClaim, VmInUse> {
        let mut occupied = self.lock();

        if occupied.contains_key(vm) {
            return Err(VmInUse);
        }

        occupied.insert(vm.clone(), Occupancy::Deleting);
        drop(occupied);

        Ok(DeletionClaim {
            registry: Arc::clone(self),
            vm: vm.clone(),
        })
    }

    fn release(&self, vm: &VmId) {
        self.lock().remove(vm);
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<VmId, Occupancy>> {
        // The map changes in single steps, so it stays valid after a panic.
        self.occupied.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn lowest_free_slot(occupied: &BTreeMap<VmId, Occupancy>, max: NonZeroU16) -> Option<Slot> {
    (0..max.get()).map(Slot::new).find(|slot| {
        !occupied
            .values()
            .any(|occupancy| *occupancy == Occupancy::Running(*slot))
    })
}

/// Keeps the VM ID and the slot of one VM.
pub struct Reservation {
    registry: Arc<Registry>,
    vm: VmId,
    slot: Slot,
    release: Release,
}

enum Release {
    OnDrop,
    Never,
}

impl Reservation {
    pub const fn vm(&self) -> &VmId {
        &self.vm
    }

    pub const fn slot(&self) -> Slot {
        self.slot
    }

    /// After a failed teardown, another VM must not get this user ID.
    pub const fn retain(&mut self) {
        self.release = Release::Never;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        match self.release {
            Release::OnDrop => self.registry.release(&self.vm),
            Release::Never => {}
        }
    }
}

/// No VM with this ID can start while its disks are deleted.
pub struct DeletionClaim {
    registry: Arc<Registry>,
    vm: VmId,
}

impl DeletionClaim {
    pub const fn vm(&self) -> &VmId {
        &self.vm
    }
}

impl Drop for DeletionClaim {
    fn drop(&mut self) {
        self.registry.release(&self.vm);
    }
}

#[cfg(test)]
pub mod examples {
    use super::{Arc, NonZeroU16, Registry};

    pub fn registry(max: u16) -> Arc<Registry> {
        Arc::new(Registry::new(NonZeroU16::new(max).unwrap()))
    }
}

#[cfg(test)]
mod tests {
    use super::examples::registry;
    use super::*;
    use crate::names::examples::vm_id;

    #[test]
    fn the_lowest_free_slot_is_used() {
        let registry = registry(3);

        let first = registry.reserve(&vm_id("a")).unwrap();
        let second = registry.reserve(&vm_id("b")).unwrap();
        assert_eq!((first.slot(), second.slot()), (Slot::new(0), Slot::new(1)));

        drop(first);
        assert_eq!(registry.reserve(&vm_id("c")).unwrap().slot(), Slot::new(0));
    }

    #[test]
    fn one_id_runs_once_and_the_number_of_vms_is_limited() {
        let registry = registry(1);
        let first = registry.reserve(&vm_id("a")).unwrap();

        // "In use" wins over "limit reached".
        assert_eq!(
            registry.reserve(&vm_id("a")).err(),
            Some(ReserveError::InUse)
        );
        assert_eq!(
            registry.reserve(&vm_id("b")).err(),
            Some(ReserveError::LimitReached)
        );

        drop(first);
        assert!(registry.reserve(&vm_id("b")).is_ok());
    }

    #[test]
    fn a_retained_slot_stays_reserved() {
        let registry = registry(2);
        let mut first = registry.reserve(&vm_id("a")).unwrap();

        first.retain();
        drop(first);

        assert_eq!(
            registry.reserve(&vm_id("a")).err(),
            Some(ReserveError::InUse)
        );
        assert_eq!(registry.claim_deletion(&vm_id("a")).err(), Some(VmInUse));
        assert_eq!(registry.reserve(&vm_id("b")).unwrap().slot(), Slot::new(1));
    }

    #[test]
    fn a_running_vm_cannot_be_deleted() {
        let registry = registry(1);
        let reservation = registry.reserve(&vm_id("a")).unwrap();

        assert_eq!(registry.claim_deletion(&vm_id("a")).err(), Some(VmInUse));

        drop(reservation);
        assert!(registry.claim_deletion(&vm_id("a")).is_ok());
    }

    #[test]
    fn a_deletion_blocks_only_its_own_id() {
        let registry = registry(1);
        let claim = registry.claim_deletion(&vm_id("a")).unwrap();

        assert_eq!(
            registry.reserve(&vm_id("a")).err(),
            Some(ReserveError::InUse)
        );
        assert_eq!(registry.claim_deletion(&vm_id("a")).err(), Some(VmInUse));
        assert_eq!(registry.reserve(&vm_id("b")).unwrap().slot(), Slot::new(0));

        drop(claim);
        assert!(registry.reserve(&vm_id("a")).is_ok());
    }
}
