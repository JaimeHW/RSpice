//! What a Verify page works out once and draws on every frame.

use std::sync::Arc;

/// `make`'s answer for `basis`, kept in `ctx`'s memory under `name` until
/// another basis is asked for. A name holds one answer, so what was worked
/// out of a deleted run or of an earlier choice is freed by the next.
pub(super) fn kept<K, T>(
    ctx: &egui::Context,
    name: &'static str,
    basis: K,
    make: impl FnOnce() -> T,
) -> Arc<T>
where
    K: Clone + PartialEq + Send + Sync + 'static,
    T: Send + Sync + 'static,
{
    let id = kept_id(name);
    if let Some((of, answer)) = ctx.data(|data| data.get_temp::<(K, Arc<T>)>(id))
        && of == basis
    {
        return answer;
    }
    let made = Arc::new(make());
    ctx.data_mut(|data| data.insert_temp(id, (basis, Arc::clone(&made))));
    made
}

fn kept_id(name: &'static str) -> egui::Id {
    egui::Id::new(("verify.kept", name))
}

/// The answer kept under `name`, whatever its basis.
#[cfg(test)]
pub(super) fn last<K, T>(ctx: &egui::Context, name: &'static str) -> Option<Arc<T>>
where
    K: Clone + Send + Sync + 'static,
    T: Send + Sync + 'static,
{
    ctx.data(|data| data.get_temp::<(K, Arc<T>)>(kept_id(name)))
        .map(|(_, answer)| answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer is made once for its basis, and freed once another basis is
    /// asked for under its name.
    #[test]
    fn a_name_keeps_one_answer_and_frees_the_one_before_it() {
        let ctx = egui::Context::default();
        let first = kept(&ctx, "trials", 1_u64, || vec![1.0_f64; 4]);
        let again = kept(&ctx, "trials", 1_u64, || unreachable!("the basis stands"));
        assert!(Arc::ptr_eq(&first, &again));
        let held = Arc::downgrade(&first);
        drop((first, again));
        assert!(held.upgrade().is_some(), "the next frame finds it");

        let second = kept(&ctx, "trials", 2_u64, || vec![2.0_f64; 4]);
        assert_eq!(*second, [2.0; 4]);
        assert!(held.upgrade().is_none(), "nothing of the first is left");
    }
}
