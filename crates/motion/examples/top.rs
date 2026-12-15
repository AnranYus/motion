//! 演示：cargo run --release --example top
use std::time::{Duration, Instant};

use motion::{ProcessFields, Refresh};

fn human(b: f64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = b;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1}{}", U[i])
}

fn main() -> motion::Result<()> {
    let mut m = motion::open()?;
    m.set_process_fields(ProcessFields::USER | ProcessFields::IO);

    let s = m.system();
    println!(
        "{} {} | kernel {} | {} | host {}",
        s.os_name, s.os_version, s.kernel_version, s.arch, s.hostname
    );
    println!(
        "CPU: {} ({} logical / {} physical) | RAM {} | uptime {:?}",
        s.cpu.brand,
        s.cpu.logical_cores,
        s.cpu.physical_cores,
        human(s.memory_total as f64),
        s.uptime()
    );
    println!("capabilities: {:?}\n", m.capabilities());

    m.refresh(Refresh::all());
    std::thread::sleep(Duration::from_secs(1));

    let t = Instant::now();
    let report = m.refresh(Refresh::all());
    let cost = t.elapsed();
    for (what, e) in &report.errors {
        eprintln!("refresh {what:?} failed: {e}");
    }

    if let Some(cpu) = m.cpu() {
        println!(
            "CPU {:.1}% | load {:?} | temp {:?} | cores: {}",
            m.cpu_usage().unwrap_or(0.0),
            cpu.load_average,
            cpu.temperature,
            m.core_usage()
                .map(|u| format!("{u:.0}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    if let Some(mem) = m.memory() {
        println!(
            "MEM {} / {} | swap {} / {}",
            human(mem.used() as f64),
            human(mem.total as f64),
            human(mem.swap_used() as f64),
            human(mem.swap_total as f64)
        );
    }
    for d in m.disks() {
        println!(
            "DISK {:<10} {:>9} / {:<9} r {:>10}/s w {:>10}/s busy {:.1}%{}",
            d.sample.name,
            human(d.sample.used as f64),
            human(d.sample.total as f64),
            human(d.read_rate.unwrap_or(0.0)),
            human(d.write_rate.unwrap_or(0.0)),
            d.busy_percent.unwrap_or(0.0),
            if d.sample.is_virtual {
                " (virtual)"
            } else {
                ""
            }
        );
    }
    for n in m.networks() {
        println!(
            "NET  {:<10} rx {:>10}/s tx {:>10}/s",
            n.sample.name,
            human(n.rx_rate.unwrap_or(0.0)),
            human(n.tx_rate.unwrap_or(0.0))
        );
    }
    for g in m.gpus() {
        if g.suspended {
            println!("GPU  {} {:?} (suspended)", g.name, g.vendor);
            continue;
        }
        let mem = |v: Option<u64>| v.map_or("-".into(), |v| human(v as f64));
        println!(
            "GPU  {} {:?} util {:?}% vram {}/{} temp {:?}C power {:?}mW",
            g.name,
            g.vendor,
            g.utilization,
            mem(g.memory_used),
            mem(g.memory_total),
            g.temperature,
            g.power_mw
        );
    }

    let mut procs: Vec<_> = m.processes().collect();
    procs.sort_by(|a, b| {
        b.cpu_percent
            .unwrap_or(-1.0)
            .total_cmp(&a.cpu_percent.unwrap_or(-1.0))
    });
    println!("\n{} processes, top 5 by CPU:", procs.len());
    for p in procs.iter().take(5) {
        println!(
            "  {:>7} {:<16} {:>6.1}% rss {:>9} uid {:?}",
            p.sample.pid,
            p.sample.name,
            p.cpu_percent.unwrap_or(0.0),
            human(p.sample.memory_rss as f64),
            p.sample.uid
        );
    }

    println!("\nprocess tree (first 12 nodes):");
    let list = m.process_list();
    for (depth, idx) in m.process_tree().depth_first().take(12) {
        println!(
            "  {}{} [{}]",
            "  ".repeat(depth),
            list[idx].name,
            list[idx].pid
        );
    }

    println!("\nfull refresh cost: {cost:?}");
    Ok(())
}
