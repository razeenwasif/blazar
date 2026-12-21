//! Deterministic reference-model fuzzing of arena identity.
//!
//! Drives the real `Arena` through inserts, removals (public and reduced
//! width), clears, probes with stale, out-of-range and foreign keys, and
//! disjoint lookups. Every step is checked against an independent model,
//! including the exact slot contents and the free-list order.

use super::*;

/// Reduced generation ceiling: slots retire when removed at this generation.
const REDUCED: u32 = 3;
const SEEDS: [u32; 4] = [1, 0x9E37_79B9, 0xDEAD_BEEF, 0x0BAD_CAFE];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cell {
    Occupied { generation: u32, value: i64 },
    Vacant { generation: u32 },
    Retired,
}

#[derive(Default)]
struct Model {
    cells: Vec<Cell>,
    /// LIFO stack; the last entry is the slot `insert` reuses next.
    free: Vec<usize>,
}

impl Model {
    fn lookup(&self, index: usize, generation: u32) -> Option<i64> {
        match self.cells.get(index)? {
            Cell::Occupied {
                generation: g,
                value,
            } if *g == generation => Some(*value),
            _ => None,
        }
    }

    /// Returns the (index, generation) the arena must hand out.
    fn insert(&mut self, value: i64) -> (usize, u32) {
        if let Some(index) = self.free.pop() {
            let Cell::Vacant { generation } = self.cells[index] else {
                panic!("free stack holds a non-vacant slot");
            };
            self.cells[index] = Cell::Occupied { generation, value };
            (index, generation)
        } else {
            self.cells.push(Cell::Occupied {
                generation: 0,
                value,
            });
            (self.cells.len() - 1, 0)
        }
    }

    fn remove(&mut self, index: usize, generation: u32, ceiling: u32) -> Option<i64> {
        let value = self.lookup(index, generation)?;
        if generation == ceiling {
            self.cells[index] = Cell::Retired;
        } else {
            self.cells[index] = Cell::Vacant {
                generation: generation + 1,
            };
            self.free.push(index);
        }
        Some(value)
    }

    fn clear(&mut self) {
        for index in 0..self.cells.len() {
            if let Cell::Occupied { generation, .. } = self.cells[index] {
                self.remove(index, generation, u32::MAX);
            }
        }
    }

    fn bump(&mut self, index: usize) {
        match &mut self.cells[index] {
            Cell::Occupied { value, .. } => *value += 1000,
            other => panic!("bump on non-occupied cell {other:?}"),
        }
    }

    fn live(&self) -> usize {
        self.cells
            .iter()
            .filter(|c| matches!(c, Cell::Occupied { .. }))
            .count()
    }
}

/// xorshift32; seeds must be nonzero.
struct Rng(u32);

impl Rng {
    fn word(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u32) -> u32 {
        self.word() % n
    }
}

#[derive(Clone, Copy)]
struct Cfg {
    seed: u32,
    steps: usize,
    /// Remove only through the reduced ceiling; no public removal or clear.
    reduced: bool,
    /// Pre-seed four occupied slots at this generation.
    preset: Option<u32>,
}

#[derive(Default, Debug)]
struct Outcome {
    reuses: usize,
    clears: usize,
    retired: usize,
    max_seen: u32,
}

struct Issued<'id> {
    key: Key<i64>,
    handle: Handle<'id, i64>,
    index: usize,
    generation: u32,
}

fn issue<'id>(a: &Arena<'id, i64>, index: usize, generation: u32) -> Issued<'id> {
    let handle = Handle {
        index: index as u32,
        generation,
        brand: PhantomData,
        payload: PhantomData,
    };
    Issued {
        key: a.to_key(handle),
        handle,
        index,
        generation,
    }
}

/// Mirrors `Arena::remove`, which is fixed to `u32::MAX`, with the reduced ceiling.
fn remove_reduced<'id>(a: &mut Arena<'id, i64>, h: Handle<'id, i64>) -> Option<i64> {
    a.get(h)?;
    a.vacate(h.index, REDUCED)
}

fn same(slot: &Slot<i64>, cell: &Cell) -> bool {
    match (slot, cell) {
        (
            Slot::Occupied { generation, value },
            Cell::Occupied {
                generation: g,
                value: v,
            },
        ) => generation == g && value == v,
        (Slot::Vacant { generation, .. }, Cell::Vacant { generation: g }) => generation == g,
        (Slot::Retired, Cell::Retired) => true,
        _ => false,
    }
}

fn assert_structure(a: &Arena<'_, i64>, m: &Model) {
    assert_eq!(a.slots.len(), m.cells.len(), "slot count");
    for (i, (slot, cell)) in a.slots.iter().zip(&m.cells).enumerate() {
        assert!(same(slot, cell), "slot {i} diverged from model ({cell:?})");
    }
    let mut chain = Vec::new();
    let mut cur = a.free;
    while let Some(i) = cur {
        assert!(chain.len() <= a.slots.len(), "free list cycle");
        chain.push(i as usize);
        cur = match a.slots[i as usize] {
            Slot::Vacant { next, .. } => next,
            _ => panic!("free list reaches a non-vacant slot"),
        };
    }
    let expect: Vec<usize> = m.free.iter().rev().copied().collect();
    assert_eq!(chain, expect, "free list order");
}

fn check_disjoint<const N: usize>(
    a: &mut Arena<'_, i64>,
    m: &mut Model,
    picks: [(Key<i64>, usize, u32); N],
) {
    let keys = picks.map(|p| p.0);
    let distinct = (0..N).all(|i| (0..i).all(|j| picks[j].1 != picks[i].1));
    let vals = picks.map(|(_, index, generation)| m.lookup(index, generation));
    let expected = if distinct && vals.iter().all(Option::is_some) {
        Some(vals.map(|v| v.unwrap()))
    } else {
        None
    };
    assert_eq!(
        a.get_disjoint_keys(keys).map(|refs| refs.map(|v| *v)),
        expected
    );
    match a.get_disjoint_mut_keys(keys) {
        None => assert!(expected.is_none(), "mut disjoint rejected a valid set"),
        Some(refs) => {
            assert!(expected.is_some(), "mut disjoint accepted an invalid set");
            for r in refs {
                *r += 1000;
            }
            for (_, index, _) in picks {
                m.bump(index);
            }
        }
    }
}

fn disjoint_step(a: &mut Arena<'_, i64>, m: &mut Model, issued: &[Issued<'_>], rng: &mut Rng) {
    let n = 1 + rng.below(4);
    let mut draw = || {
        let x = &issued[rng.below(issued.len() as u32) as usize];
        (x.key, x.index, x.generation)
    };
    match n {
        1 => check_disjoint(a, m, std::array::from_fn::<_, 1, _>(|_| draw())),
        2 => check_disjoint(a, m, std::array::from_fn::<_, 2, _>(|_| draw())),
        3 => check_disjoint(a, m, std::array::from_fn::<_, 3, _>(|_| draw())),
        _ => check_disjoint(a, m, std::array::from_fn::<_, 4, _>(|_| draw())),
    }
}

fn run<'id>(a: &mut Arena<'id, i64>, cfg: Cfg) -> Outcome {
    let mut rng = Rng(cfg.seed);
    let mut m = Model::default();
    let mut issued: Vec<Issued<'id>> = Vec::new();
    let mut out = Outcome::default();

    if let Some(generation) = cfg.preset {
        for index in 0..4 {
            let value = -(index as i64) - 1;
            a.slots.push(Slot::Occupied { generation, value });
            m.cells.push(Cell::Occupied { generation, value });
            issued.push(issue(a, index, generation));
        }
    }

    for step in 0..cfg.steps {
        let live = m.live();
        if live < 2 || (live < 24 && rng.below(2) == 0) {
            let value = step as i64;
            let h = a.insert(value).unwrap();
            let (index, generation) = m.insert(value);
            assert_eq!((h.index as usize, h.generation), (index, generation));
            if generation > 0 {
                out.reuses += 1;
            }
            issued.push(Issued {
                key: a.to_key(h),
                handle: h,
                index,
                generation,
            });
        } else if !cfg.reduced && rng.below(200) == 0 {
            a.clear();
            m.clear();
            out.clears += 1;
        } else {
            // Prefer live keys so that retirement is actually reached; stale ones still get drawn.
            let live_ids: Vec<usize> = (0..issued.len())
                .filter(|&i| m.lookup(issued[i].index, issued[i].generation).is_some())
                .collect();
            let pick = if live_ids.is_empty() || rng.below(5) == 0 {
                rng.below(issued.len() as u32) as usize
            } else {
                live_ids[rng.below(live_ids.len() as u32) as usize]
            };
            let (handle, key) = (issued[pick].handle, issued[pick].key);
            let (index, generation) = (issued[pick].index, issued[pick].generation);
            if cfg.reduced {
                let want = m.remove(index, generation, REDUCED);
                assert_eq!(remove_reduced(a, handle), want, "reduced remove");
            } else {
                let want = m.remove(index, generation, u32::MAX);
                let got = if rng.below(2) == 0 {
                    a.remove(handle)
                } else {
                    a.remove_by_key(key)
                };
                assert_eq!(got, want, "public remove");
            }
        }

        // Foreign arena identity must never resolve, and must never remove.
        for (i, k) in issued.iter().enumerate().rev().take(64) {
            let foreign = Key {
                arena_id: a.id.wrapping_add(1),
                ..k.key
            };
            assert!(a.get_by_key(foreign).is_none(), "foreign get hit #{i}");
            if !cfg.reduced {
                assert!(a.remove_by_key(foreign).is_none(), "foreign remove hit");
            }
        }

        // Arbitrary keys, including out-of-range indices and extreme generations.
        let index = rng.below(m.cells.len() as u32 + 2) as usize;
        let generation =
            [0, 1, 2, 3, REDUCED, REDUCED + 1, u32::MAX - 1, u32::MAX][rng.below(8) as usize];
        let probe = Key {
            arena_id: a.id,
            index: index as u32,
            generation,
            payload: PhantomData,
        };
        assert_eq!(a.get_by_key(probe).copied(), m.lookup(index, generation));

        if rng.below(4) == 0 && !issued.is_empty() {
            disjoint_step(a, &mut m, &issued, &mut rng);
        }

        assert_structure(a, &m);
        if step % 8 == 0 {
            for k in &issued {
                let want = m.lookup(k.index, k.generation);
                assert_eq!(a.get_by_key(k.key).copied(), want, "key sweep");
                assert_eq!(a.get(k.handle).copied(), want, "handle sweep");
            }
        }
    }

    for k in &issued {
        let want = m.lookup(k.index, k.generation);
        assert_eq!(a.get_by_key(k.key).copied(), want, "final key sweep");
    }
    assert!(a.get_disjoint_keys::<0>([]).is_none());

    out.retired = m
        .cells
        .iter()
        .filter(|c| matches!(c, Cell::Retired))
        .count();
    out.max_seen = m
        .cells
        .iter()
        .filter_map(|c| match *c {
            Cell::Occupied { generation, .. } | Cell::Vacant { generation } => Some(generation),
            Cell::Retired => None,
        })
        .max()
        .unwrap_or(0);
    out
}

#[test]
fn reduced_width_matches_model_and_retires() {
    for seed in SEEDS {
        let out = with_arena(|mut a| {
            run(
                &mut a,
                Cfg {
                    seed,
                    steps: 2000,
                    reduced: true,
                    preset: None,
                },
            )
        })
        .unwrap();
        assert!(out.reuses > 0 && out.retired > 0, "seed {seed}: {out:?}");
        assert!(out.max_seen <= REDUCED, "seed {seed}: {out:?}");
    }
}

#[test]
fn full_width_public_removal_and_clear_match_model() {
    for seed in SEEDS {
        let out = with_arena(|mut a| {
            run(
                &mut a,
                Cfg {
                    seed,
                    steps: 2000,
                    reduced: false,
                    preset: None,
                },
            )
        })
        .unwrap();
        assert!(out.reuses > 0 && out.clears > 0, "seed {seed}: {out:?}");
    }
}

#[test]
fn max_generation_retires_and_is_never_reused() {
    for seed in SEEDS {
        let out = with_arena(|mut a| {
            run(
                &mut a,
                Cfg {
                    seed,
                    steps: 2000,
                    reduced: false,
                    preset: Some(u32::MAX - 2),
                },
            )
        })
        .unwrap();
        assert!(out.retired > 0, "seed {seed}: MAX never retired: {out:?}");
    }
}

#[test]
fn cross_arena_keys_never_alias() {
    with_arena(|mut outer| {
        let mut foreign = Vec::new();
        for v in 0..4i64 {
            let h = outer.insert(v).unwrap();
            foreign.push(outer.to_key(h));
        }
        let stale = foreign[0];
        assert_eq!(outer.remove_by_key(stale), Some(0));

        let mut inner_keys = Vec::new();
        with_arena(|mut inner| {
            let mut own = Vec::new();
            for v in 100..104i64 {
                let h = inner.insert(v).unwrap();
                own.push(inner.to_key(h));
            }
            for i in 0..own.len() {
                let live = own[(i + 1) % own.len()];
                for bad in [
                    foreign[i],
                    Key {
                        index: u32::MAX,
                        ..own[i]
                    },
                ] {
                    for keys in [[live, bad], [bad, live]] {
                        assert!(inner.get_disjoint_keys(keys).is_none());
                        assert!(inner.get_disjoint_mut_keys(keys).is_none());
                    }
                }
            }
            // Same index and generation numbers as the outer keys; only identity differs.
            for &k in &foreign {
                assert!(inner.get_by_key(k).is_none());
                assert!(inner.remove_by_key(k).is_none());
            }
            assert!(inner.get_disjoint_keys([own[0], foreign[1]]).is_none());
            assert!(inner.get_disjoint_mut_keys([foreign[2], own[2]]).is_none());
            for (i, &k) in own.iter().enumerate() {
                assert_eq!(inner.get_by_key(k), Some(&(100 + i as i64)));
            }
            inner_keys.extend(own);
        })
        .unwrap();

        // Reuse slot 0 in the outer arena: the old outer key stays stale, and
        // the inner arena's index-0/generation-0 key must not reach the new value.
        let fresh_handle = outer.insert(99).unwrap();
        assert_eq!(fresh_handle.index, stale.index);
        assert_eq!(fresh_handle.generation, stale.generation + 1);
        let fresh = outer.to_key(fresh_handle);
        assert_ne!(inner_keys[0].arena_id, fresh.arena_id);
        for &k in &inner_keys {
            assert!(outer.get_by_key(k).is_none());
            assert!(outer.remove_by_key(k).is_none());
        }
        assert!(outer.get_by_key(stale).is_none());
        assert_eq!(outer.get_by_key(fresh), Some(&99));
        for (i, &k) in foreign.iter().enumerate().skip(1) {
            assert_eq!(outer.get_by_key(k), Some(&(i as i64)));
        }
    })
    .unwrap();
}
