//! 测量稳态刷新开销：cargo run --release --example bench
use motion::Refresh;
use std::time::Instant;

fn main() -> motion::Result<()> {
    let mut m = motion::open()?;
    for what in [
        Refresh::all(),
        Refresh::all() - Refresh::PROCESSES,
        Refresh::PROCESSES,
    ] {
        m.refresh(what);
        let n = 200;
        let t = Instant::now();
        for _ in 0..n {
            m.refresh(what);
        }
        println!("{what:?}: {:?} / refresh", t.elapsed() / n);
    }
    Ok(())
}
