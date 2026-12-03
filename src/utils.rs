use chrono::Duration;
use std::time::SystemTime;

pub fn format_size(size: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    if size >= GB {
        format!("{:.1} GB", size as f64 / GB as f64)
    } else if size >= MB {
        format!("{:.1} MB", size as f64 / MB as f64)
    } else if size >= KB {
        format!("{:.1} KB", size as f64 / KB as f64)
    } else {
        format!("{size} B")
    }
}

pub fn format_time(time: SystemTime) -> String {
    let now = SystemTime::now();
    match now.duration_since(time) {
        Ok(duration) => {
            if duration < Duration::minutes(1).to_std().unwrap() {
                format!("{} seconds ago", duration.as_secs())
            } else if duration < Duration::hours(1).to_std().unwrap() {
                format!("{} minutes ago", duration.as_secs() / 60)
            } else if duration < Duration::days(1).to_std().unwrap() {
                format!("{} hours ago", duration.as_secs() / 3600)
            } else if duration < Duration::weeks(1).to_std().unwrap() {
                format!("{} days ago", duration.as_secs() / (3600 * 24))
            } else if duration < Duration::weeks(4).to_std().unwrap() {
                format!("{} weeks ago", duration.as_secs() / (3600 * 24 * 7))
            } else if duration < Duration::days(365).to_std().unwrap() {
                format!("{} months ago", duration.as_secs() / (3600 * 24 * 30))
            } else {
                format!("{} years ago", duration.as_secs() / (3600 * 24 * 365))
            }
        }
        Err(_) => "Unknown".to_string(),
    }
}

#[cfg(unix)]
pub fn format_permissions(mode: u32) -> String {
    let user = format!(
        "{}{}{}",
        if mode & 0o400 != 0 { "r" } else { "-" },
        if mode & 0o200 != 0 { "w" } else { "-" },
        if mode & 0o100 != 0 { "x" } else { "-" }
    );
    let group = format!(
        "{}{}{}",
        if mode & 0o040 != 0 { "r" } else { "-" },
        if mode & 0o020 != 0 { "w" } else { "-" },
        if mode & 0o010 != 0 { "x" } else { "-" }
    );
    let other = format!(
        "{}{}{}",
        if mode & 0o004 != 0 { "r" } else { "-" },
        if mode & 0o002 != 0 { "w" } else { "-" },
        if mode & 0o001 != 0 { "x" } else { "-" }
    );
    format!("{user}{group}{other}")
}

#[cfg(windows)]
pub fn format_permissions(_metadata: &std::fs::Metadata) -> String {
    "N/A".to_string()
}

/// Space actually occupied on disk (like `du`), not the apparent length.
/// Sparse files (e.g. partially downloaded torrents) report only allocated blocks.
#[cfg(unix)]
pub fn disk_usage(md: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    md.blocks() * 512
}

#[cfg(not(unix))]
pub fn disk_usage(md: &std::fs::Metadata) -> u64 {
    md.len()
}

/// Compute recursive sizes for many directories at once using a single
/// multi-threaded walk (via the `ignore` crate). Returns sizes in the same
/// order as `dirs`. Symlinks are not followed; hidden/ignored files are counted.
pub fn calculate_directory_sizes(dirs: &[std::path::PathBuf]) -> Vec<u64> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    if dirs.is_empty() {
        return Vec::new();
    }

    let totals: Arc<Vec<AtomicU64>> = Arc::new(dirs.iter().map(|_| AtomicU64::new(0)).collect());
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(16);

    // Walk each top-level dir with its own parallel walker, sharing the thread budget.
    let mut builder = ignore::WalkBuilder::new(&dirs[0]);
    for d in &dirs[1..] {
        builder.add(d);
    }
    builder
        .standard_filters(false)
        .follow_links(false)
        .same_file_system(false)
        .threads(threads);

    let roots: Arc<Vec<std::path::PathBuf>> = Arc::new(dirs.to_vec());
    // Hardlinked files (nlink > 1) are only counted once, like `du`.
    let seen_links: Arc<std::sync::Mutex<std::collections::HashSet<(u64, u64)>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));

    // Per-thread accumulator, flushed into the shared totals on drop.
    struct Local {
        sums: Vec<u64>,
        totals: Arc<Vec<AtomicU64>>,
    }
    impl Drop for Local {
        fn drop(&mut self) {
            for (i, s) in self.sums.iter().enumerate() {
                if *s != 0 {
                    self.totals[i].fetch_add(*s, Ordering::Relaxed);
                }
            }
        }
    }

    builder.build_parallel().run(|| {
        let mut local = Local {
            sums: vec![0; roots.len()],
            totals: Arc::clone(&totals),
        };
        let roots = Arc::clone(&roots);
        #[allow(unused_variables)]
        let seen_links = Arc::clone(&seen_links);
        let mut last_idx = 0usize;
        Box::new(move |res| {
            let entry = match res {
                Ok(e) => e,
                Err(_) => return ignore::WalkState::Continue,
            };
            if entry.depth() == 0 {
                return ignore::WalkState::Continue;
            }
            let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
            if !is_file {
                return ignore::WalkState::Continue;
            }
            if let Ok(md) = entry.metadata() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if md.nlink() > 1
                        && !seen_links.lock().unwrap().insert((md.dev(), md.ino()))
                    {
                        return ignore::WalkState::Continue;
                    }
                }
                let p = entry.path();
                // Find which root this entry belongs to (cache last match).
                let idx = if p.starts_with(&roots[last_idx]) {
                    last_idx
                } else {
                    match roots.iter().position(|r| p.starts_with(r)) {
                        Some(i) => i,
                        None => return ignore::WalkState::Continue,
                    }
                };
                last_idx = idx;
                local.sums[idx] += disk_usage(&md);
            }
            ignore::WalkState::Continue
        })
    });

    totals.iter().map(|a| a.load(Ordering::Relaxed)).collect()
}

pub fn colorize_borders(table_str: &str, theme: &crate::themes::Theme) -> String {
    let border_color = format!(
        "\x1b[38;2;{};{};{}m",
        theme.border.0, theme.border.1, theme.border.2
    );
    let reset_color = "\x1b[0m";

    table_str
        .lines()
        .map(|line| {
            let mut colored_line = String::new();
            for ch in line.chars() {
                match ch {
                    '╭' | '╮' | '╰' | '╯' | '│' | '─' | '┼' | '├' | '┤' | '┬' | '┴' | '═' | '╞'
                    | '╡' => {
                        colored_line.push_str(&format!("{border_color}{ch}{reset_color}"));
                    }
                    _ => {
                        colored_line.push(ch);
                    }
                }
            }
            colored_line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

