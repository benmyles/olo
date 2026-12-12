//! Measure the cost of sealing and syncing a vault. The gateway tests
//! check when the saver writes bookkeeping and account changes.

use olo_token_pool::{
    model::{Account, Provider},
    store::Store,
};

/// How long a save takes (sealed, written, the file and its folder synced):
/// `cargo test --release -p olo-token-pool --test saves save_time -- --ignored --nocapture`.
#[test]
#[ignore]
fn save_time() {
    let dir = std::path::PathBuf::from(format!("/var/tmp/olo-pool-save-time-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: this test alone uses the variable.
    unsafe { std::env::set_var("OLO_POOL_KEYFILE", dir.join("key")) };
    let (store, mut saved) = Store::open_at(dir.join("pool.vault")).unwrap();
    for i in 0..8 {
        saved.accounts.push(Account::new(format!("claude-{i}"), format!("claude-{i}"), Provider::Claude));
    }
    let mut took: Vec<f64> = (0..60)
        .map(|_| {
            let t = std::time::Instant::now();
            store.save(&saved).unwrap();
            t.elapsed().as_secs_f64() * 1e3
        })
        .collect();
    took.sort_by(f64::total_cmp);
    println!("a save: median {:.2} ms, 90th {:.2} ms, most {:.2} ms", took[30], took[54], took[59]);
    let _ = std::fs::remove_dir_all(&dir);
}
