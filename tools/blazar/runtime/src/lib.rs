#![forbid(unsafe_code)]
//! Generational storage for Blazar. Link one runtime instance per process.
//! Persistent keys are local to that instance, never serialized identities.
//!
//! Handles from different invocations cannot mix:
//! ```compile_fail,E0521
//! use rustpp_rt::with_arena;
//! with_arena(|mut a| {
//!     let h = a.insert(3).unwrap();
//!     with_arena(|b| { let _ = b.get(h); }).unwrap();
//! }).unwrap();
//! ```
//! A handle cannot escape:
//! ```compile_fail
//! rustpp_rt::with_arena(|mut a| a.insert(3).unwrap()).unwrap();
//! ```

mod armed;
#[cfg(test)]
mod identity_model;
pub use armed::Armed;

use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};

type Brand<'id> = PhantomData<fn(&'id ()) -> &'id ()>;
type Payload<T> = PhantomData<fn(T) -> T>;

#[derive(Debug, PartialEq, Eq)]
pub enum AllocError {
    IdExhausted,
    IndexExhausted,
    Capacity,
}

#[repr(C)]
pub struct Handle<'id, T> {
    index: u32,
    generation: u32,
    brand: Brand<'id>,
    payload: Payload<T>,
}

#[repr(C)]
pub struct Key<T> {
    arena_id: u64,
    index: u32,
    generation: u32,
    payload: Payload<T>,
}

impl<T> Copy for Handle<'_, T> {}
impl<T> Clone for Handle<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Key<T> {}
impl<T> Clone for Key<T> {
    fn clone(&self) -> Self {
        *self
    }
}

enum Slot<T> {
    Occupied { generation: u32, value: T },
    Vacant { generation: u32, next: Option<u32> },
    Retired,
}

pub struct Arena<'id, T> {
    brand: Brand<'id>,
    id: u64,
    slots: Vec<Slot<T>>,
    free: Option<u32>,
}

static LAST_ID: AtomicU64 = AtomicU64::new(0);
fn allocate_id(last: &AtomicU64) -> Result<u64, AllocError> {
    last.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map(|previous| previous + 1)
        .map_err(|_| AllocError::IdExhausted)
}

pub fn with_arena<T, R>(f: impl for<'id> FnOnce(Arena<'id, T>) -> R) -> Result<R, AllocError> {
    Ok(f(Arena {
        brand: PhantomData,
        id: allocate_id(&LAST_ID)?,
        slots: Vec::new(),
        free: None,
    }))
}

impl<'id, T> Arena<'id, T> {
    pub fn insert(&mut self, value: T) -> Result<Handle<'id, T>, AllocError> {
        let (index, generation) = if let Some(index) = self.free {
            let slot = &mut self.slots[index as usize];
            let Slot::Vacant { generation, next } = *slot else {
                unreachable!("free list invariant")
            };
            self.free = next;
            *slot = Slot::Occupied { generation, value };
            (index, generation)
        } else {
            let index = u32::try_from(self.slots.len()).map_err(|_| AllocError::IndexExhausted)?;
            self.slots
                .try_reserve(1)
                .map_err(|_| AllocError::Capacity)?;
            self.slots.push(Slot::Occupied {
                generation: 0,
                value,
            });
            (index, 0)
        };
        Ok(Handle {
            index,
            generation,
            brand: PhantomData,
            payload: PhantomData,
        })
    }
    pub fn to_key(&self, h: Handle<'id, T>) -> Key<T> {
        Key {
            arena_id: self.id,
            index: h.index,
            generation: h.generation,
            payload: PhantomData,
        }
    }
    fn handle(&self, k: Key<T>) -> Option<Handle<'id, T>> {
        (self.id == k.arena_id).then_some(Handle {
            index: k.index,
            generation: k.generation,
            brand: PhantomData,
            payload: PhantomData,
        })
    }
    pub fn get(&self, h: Handle<'id, T>) -> Option<&T> {
        match self.slots.get(h.index as usize)? {
            Slot::Occupied { generation, value } if *generation == h.generation => Some(value),
            _ => None,
        }
    }
    pub fn get_by_key(&self, k: Key<T>) -> Option<&T> {
        self.get(self.handle(k)?)
    }
    pub fn remove_by_key(&mut self, k: Key<T>) -> Option<T> {
        self.remove(self.handle(k)?)
    }
    pub fn remove(&mut self, h: Handle<'id, T>) -> Option<T> {
        self.get(h)?;
        self.vacate(h.index, u32::MAX)
    }
    // Parameterized ceiling lets reduced-width tests exercise the real transition.
    fn vacate(&mut self, index: u32, ceiling: u32) -> Option<T> {
        let slot = &mut self.slots[index as usize];
        let Slot::Occupied { generation, .. } = *slot else {
            return None;
        };
        let new = if generation == ceiling {
            Slot::Retired
        } else {
            Slot::Vacant {
                generation: generation + 1,
                next: self.free.replace(index),
            }
        };
        let Slot::Occupied { value, .. } = std::mem::replace(slot, new) else {
            unreachable!()
        };
        Some(value)
    }
    pub fn clear(&mut self) {
        for i in 0..self.slots.len() {
            self.vacate(u32::try_from(i).expect("checked on insertion"), u32::MAX);
        }
    }

    // Sort only index-position pairs. Validate identity, occupancy, bounds,
    // generation and uniqueness before taking any reference into the body.
    fn validate<const N: usize>(&self, keys: [Key<T>; N]) -> Option<[(usize, usize); N]> {
        if !(1..=4).contains(&N) {
            return None;
        }
        let mut order = std::array::from_fn(|i| (keys[i].index as usize, i));
        order.sort_unstable();
        let mut previous = None;
        for (index, i) in order {
            if previous == Some(index) {
                return None;
            }
            self.get_by_key(keys[i])?;
            previous = Some(index);
        }
        Some(order)
    }
    pub fn get_disjoint_keys<const N: usize>(&self, keys: [Key<T>; N]) -> Option<[&T; N]> {
        self.validate(keys)?;
        Some(keys.map(|k| match &self.slots[k.index as usize] {
            Slot::Occupied { value, .. } => value,
            _ => unreachable!("validated"),
        }))
    }
    pub fn get_disjoint_mut_keys<const N: usize>(
        &mut self,
        keys: [Key<T>; N],
    ) -> Option<[&mut T; N]> {
        let order = self.validate(keys)?;
        let mut out = [const { None }; N];
        let mut rest = &mut self.slots[..];
        let mut offset = 0;
        for (index, pos) in order {
            let (_, tail) = rest.split_at_mut(index - offset);
            let (slot, remaining) = tail.split_first_mut()?;
            let Slot::Occupied { value, .. } = slot else {
                unreachable!("validated")
            };
            out[pos] = Some(value);
            rest = remaining;
            offset = index + 1;
        }
        Some(out.map(|v| v.expect("permutation")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_and_exhaustion() {
        fn copy<T: Copy>() {}
        copy::<Key<String>>();
        copy::<Handle<'static, String>>();
        assert_eq!(size_of::<Key<String>>(), 16);
        assert_eq!(size_of::<Handle<'static, String>>(), 8);
        let last = AtomicU64::new(u64::MAX - 1);
        assert_eq!(allocate_id(&last), Ok(u64::MAX));
        assert_eq!(allocate_id(&last), Err(AllocError::IdExhausted));
        assert_eq!(last.load(Ordering::Relaxed), u64::MAX);
    }

    #[test]
    fn max_retires_and_clear_never_revives() {
        with_arena(|mut a| {
            let mut h = a.insert(7).unwrap();
            h.generation = u32::MAX;
            a.slots[0] = Slot::Occupied {
                value: 7,
                generation: u32::MAX,
            };
            let k = a.to_key(h);
            assert_eq!(a.remove(h), Some(7));
            assert!(matches!(a.slots[0], Slot::Retired));
            let next = a.insert(8).unwrap();
            assert_ne!(h.index, next.index);
            a.clear();
            a.clear();
            let replacement = a.insert(9).unwrap();
            assert_eq!(replacement.index, next.index);
            assert!(a.get_by_key(k).is_none() && a.get(next).is_none());
            assert_eq!(a.remove_by_key(k), None);
            assert_eq!(a.get(replacement), Some(&9));
        })
        .unwrap();
    }

    #[test]
    fn reduced_width_model() {
        // Eight generations per slot. Draw a deterministic sequence of
        // removals while retaining every old key and an independent live set.
        with_arena(|mut a| {
            let mut seed = 1234567u32;
            let mut live = Vec::new();
            let mut stale = Vec::new();
            for value in 0..4096 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                if live.len() == 16 || (!live.is_empty() && seed & 128 != 0) {
                    let (k, v): (Key<i32>, i32) = live.swap_remove(seed as usize % live.len());
                    assert_eq!(a.vacate(k.index, 7), Some(v));
                    stale.push(k);
                } else {
                    let h = a.insert(value).unwrap();
                    live.push((a.to_key(h), value));
                }
                for &(k, v) in &live {
                    assert_eq!(a.get_by_key(k), Some(&v));
                }
                for &k in &stale {
                    assert!(a.get_by_key(k).is_none());
                }
            }
            assert!(a.slots.iter().any(|s| matches!(s, Slot::Retired)));
        })
        .unwrap();
    }

    #[test]
    fn every_order_and_duplicate_pattern() {
        with_arena(|mut a| {
            let keys: [_; 4] = std::array::from_fn(|i| {
                let h = a.insert(i).unwrap();
                a.to_key(h)
            });
            fn all<const N: usize>(a: &mut Arena<'_, usize>, keys: [Key<usize>; 4]) {
                let mut accepted = 0;
                for code in 0..4usize.pow(N as u32) {
                    let order: [usize; N] = std::array::from_fn(|i| (code >> (2 * i)) & 3);
                    let group = order.map(|i| keys[i]);
                    let unique = (0..N).all(|i| !order[..i].contains(&order[i]));
                    assert_eq!(
                        a.get_disjoint_keys(group).map(|refs| refs.map(|v| *v)),
                        unique.then_some(order)
                    );
                    let result = a.get_disjoint_mut_keys(group).map(|refs| refs.map(|v| *v));
                    assert_eq!(result, unique.then_some(order));
                    accepted += usize::from(result.is_some());
                }
                assert_eq!(accepted, (0..N).map(|i| 4 - i).product::<usize>());
            }
            all::<1>(&mut a, keys);
            all::<2>(&mut a, keys);
            all::<3>(&mut a, keys);
            all::<4>(&mut a, keys);
            assert!(a.get_disjoint_mut_keys([]).is_none());
            let out = Key {
                index: u32::MAX,
                ..keys[0]
            };
            assert!(a.get_disjoint_mut_keys([out]).is_none());
            a.remove_by_key(keys[1]).unwrap();
            assert!(a.get_disjoint_keys([keys[1]]).is_none());
        })
        .unwrap();
    }
}
