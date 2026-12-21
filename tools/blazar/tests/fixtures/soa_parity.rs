// Deterministic external consumer: compare every column after each operation.
use rows::*;
fn main() {
    let mut state = 721u64;
    let mut rows = RowLayoutColumns::default();
    let mut model = Vec::new();
    for i in 0..10000 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let index = (state as usize) % model.len().max(1);
        match (state >> 32) % 4 {
            0 if !model.is_empty() => {
                let r = rows.swap_remove(index);
                assert_eq!((r.y, r.height, r.unread), model.swap_remove(index));
            }
            1 if !model.is_empty() => {
                let (h, y) = rows.cols_mut_height_y();
                h[index] += 1.;
                y[index] -= 1.;
                let (x, z, _): &mut (f32, f32, bool) = &mut model[index];
                *x -= 1.;
                *z += 1.;
            }
            2 if !model.is_empty() => {
                rows.col_mut_unread()[index] ^= true;
                model[index].2 ^= true;
            }
            _ => {
                let (y, height, unread) = (i as f32, 17., i % 2 == 0);
                assert_eq!(
                    rows.push(RowLayout { y, height, unread }).unwrap(),
                    model.len()
                );
                model.push((y, height, unread));
            }
        }
        assert_eq!(rows.len(), model.len());
        for (j, r) in model.iter().enumerate() {
            assert_eq!(
                (
                    rows.col_ref_y()[j],
                    rows.col_ref_height()[j],
                    rows.col_ref_unread()[j]
                ),
                *r
            );
        }
    }
    println!("10000 transitions matched independent row vector");
}
