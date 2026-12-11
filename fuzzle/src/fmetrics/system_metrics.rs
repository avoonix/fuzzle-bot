use metrics::{describe_gauge, gauge};
use std::time::{Duration, Instant};
use tokio::time::interval;

pub fn start_system_metrics_task() {
    describe_gauge!(
        "fuzzle_process_memory_rss_bytes",
        metrics::Unit::Bytes,
        "Resident Set Size (RSS) memory usage of the process"
    );
    describe_gauge!("fuzzle_process_memory_virtual_bytes", metrics::Unit::Bytes, "Virtual memory usage of the process");
    describe_gauge!("fuzzle_process_cpu_usage_percent", metrics::Unit::Percent, "CPU usage percent of the process");
    describe_gauge!("fuzzle_process_uptime_seconds", metrics::Unit::Seconds, "Uptime of the process in seconds");
    describe_gauge!("fuzzle_process_open_fds", metrics::Unit::Count, "Number of open file descriptors");

    tokio::spawn(async move {
        let start = Instant::now();
        let mut last_cpu: Option<(f64, Instant)> = None;
        let mut ticker = interval(Duration::from_secs(5));

        loop {
            ticker.tick().await;

            let stats = match read_process_stats() {
                Ok(stats) => stats,
                Err(err) => {
                    tracing::error!(?err, "system metrics unavailable");
                    return;
                }
            };
            let now = Instant::now();

            gauge!("fuzzle_process_memory_rss_bytes").set(stats.rss_bytes);
            gauge!("fuzzle_process_memory_virtual_bytes").set(stats.virtual_bytes);
            if let Some((cpu_seconds, at)) = last_cpu {
                gauge!("fuzzle_process_cpu_usage_percent")
                    .set((stats.cpu_seconds - cpu_seconds) / now.duration_since(at).as_secs_f64() * 100.0);
            }
            last_cpu = Some((stats.cpu_seconds, now));
            gauge!("fuzzle_process_uptime_seconds").set(start.elapsed().as_secs_f64());
            gauge!("fuzzle_process_open_fds").set(stats.open_fds);
        }
    });
}

const CLOCK_TICKS_PER_SECOND: f64 = 100.0;

struct ProcessStats {
    rss_bytes: f64,
    virtual_bytes: f64,
    cpu_seconds: f64,
    open_fds: f64,
}

fn read_process_stats() -> std::io::Result<ProcessStats> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    let bytes = |key: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key)?.trim().strip_suffix(" kB")?.parse::<f64>().ok())
            .map_or(0.0, |kib| kib * 1024.0)
    };
    let stat = std::fs::read_to_string("/proc/self/stat")?;
    let fields: Vec<&str> = stat
        .rsplit_once(") ")
        .map(|(_, rest)| rest.split(' ').collect())
        .unwrap_or_default();
    let ticks = |index: usize| {
        fields
            .get(index)
            .and_then(|field| field.parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    Ok(ProcessStats {
        rss_bytes: bytes("VmRSS:"),
        virtual_bytes: bytes("VmSize:"),
        cpu_seconds: (ticks(11) + ticks(12)) / CLOCK_TICKS_PER_SECOND,
        open_fds: std::fs::read_dir("/proc/self/fd")?.count() as f64,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_own_process() {
        let stats = super::read_process_stats().expect("/proc/self to be readable");
        assert!(stats.rss_bytes > 0.0 && stats.virtual_bytes >= stats.rss_bytes);
        assert!(stats.cpu_seconds >= 0.0 && stats.open_fds > 0.0);
    }
}
