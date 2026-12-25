//! Per-core probe recovery slots.
//!
//! `read_u32_catching` / `write_u32_catching` arm one slot on the calling
//! core. `exception.s` indexes the same array by `MPIDR_EL1` Aff0, so a
//! fault on another core cannot resume this core's recover point. Early
//! boot runs before `TPIDR_EL1` is set, so the CPU id comes from `MPIDR`
//! rather than the per-CPU struct.

/// Same core count as [`crate::percpu::NCPU`]. `exception.s` compares Aff0
/// against this value.
pub const NCPU: usize = 4;

const _: () = assert!(NCPU == 4);

/// Aff0 names the core on virt, Pi 4, and Pi 5. A value outside `0..NCPU`
/// is not a slot this kernel owns.
pub fn cpu_slot(mpidr: u64) -> Option<usize> {
    let id = (mpidr & 0xff) as usize;
    (id < NCPU).then_some(id)
}

/// Take this core's recover PC and clear the slot. `None` means the fault
/// is not a probe on this core. The live kernel does this in `exception.s`.
#[cfg(test)]
pub fn take_recover(slots: &mut [u64; NCPU], cpu: usize) -> Option<u64> {
    if cpu >= NCPU {
        return None;
    }
    let recover = slots[cpu];
    if recover == 0 {
        None
    } else {
        slots[cpu] = 0;
        Some(recover)
    }
}

/// Arm this core's slot. Other cores keep their own recover points.
/// The live kernel stores the recover PC with a volatile write.
#[cfg(test)]
pub fn arm_recover(slots: &mut [u64; NCPU], cpu: usize, recover: u64) {
    if cpu < NCPU {
        slots[cpu] = recover;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aff0_selects_the_slot() {
        assert_eq!(cpu_slot(0), Some(0));
        assert_eq!(cpu_slot(1), Some(1));
        assert_eq!(cpu_slot(0xff00_0003), Some(3));
        assert_eq!(cpu_slot(4), None);
        assert_eq!(cpu_slot(0x100), Some(0));
    }

    #[test]
    fn cores_do_not_share_a_recover_point() {
        let mut slots = [0u64; NCPU];
        arm_recover(&mut slots, 0, 0x1000);
        arm_recover(&mut slots, 1, 0x2000);
        assert_eq!(take_recover(&mut slots, 1), Some(0x2000));
        assert_eq!(slots[1], 0);
        assert_eq!(slots[0], 0x1000);
        assert_eq!(take_recover(&mut slots, 0), Some(0x1000));
        assert_eq!(take_recover(&mut slots, 0), None);
    }

    #[test]
    fn unarmed_core_does_not_steal_another_slot() {
        let mut slots = [0u64; NCPU];
        arm_recover(&mut slots, 0, 0xabc);
        assert_eq!(take_recover(&mut slots, 2), None);
        assert_eq!(slots[0], 0xabc);
        assert_eq!(take_recover(&mut slots, 9), None);
        assert_eq!(slots[0], 0xabc);
    }

    #[test]
    fn concurrent_cores_keep_independent_slots() {
        use std::sync::{Arc, Mutex};
        use std::thread;

        let slots = Arc::new(Mutex::new([0u64; NCPU]));
        let mut joins = Vec::new();
        for cpu in 0..NCPU {
            let slots = Arc::clone(&slots);
            joins.push(thread::spawn(move || {
                let recover = 0x1000 + cpu as u64;
                {
                    let mut guard = slots.lock().unwrap();
                    arm_recover(&mut guard, cpu, recover);
                }
                let mut guard = slots.lock().unwrap();
                assert_eq!(take_recover(&mut guard, cpu), Some(recover));
            }));
        }
        for join in joins {
            join.join().unwrap();
        }
        assert_eq!(*slots.lock().unwrap(), [0; NCPU]);
    }
}
