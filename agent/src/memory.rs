//! The Linux builds' allocator. They're static musl binaries linked by Zig,
//! which puts its own malloc in them (std.heap.SmpAllocator). That one keeps
//! small blocks that are freed on a list per CPU, looks at only two of those
//! lists before it maps more, and never gives them back. The session server
//! answers each request on a thread of its own, several a second for weeks,
//! and grew by gigabytes.
//!
//! mimalloc's `override` takes C's malloc too: without it a little still stayed
//! behind. `no_thp` keeps it from asking for huge pages, which made an idle
//! agent several times bigger.

#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(all(test, target_env = "musl"))]
mod tests {
    use serde_json::json;

    /// This process's own memory (RssAnon), in kB.
    fn used() -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find_map(|l| l.strip_prefix("RssAnon:")).unwrap();
        line.trim().trim_end_matches(" kB").parse().unwrap()
    }

    /// What the server does for `list`, from 8 clients at once: a thread per
    /// request, which builds the reply, writes it out and ends.
    fn requests(each: usize) {
        let client = || {
            for _ in 0..each {
                let request = || {
                    let sessions: Vec<_> = (0..14).map(|i| json!({ "name": format!("s{i}"), "title": "a title", "cwd": "/home/someone/a/folder", "status": "running", "created": i, "exit_code": null })).collect();
                    serde_json::to_vec(&json!({ "sessions": sessions, "ok": true })).unwrap().len()
                };
                assert!(std::thread::spawn(request).join().unwrap() > 0);
            }
        };
        std::thread::scope(|s| (0..8).for_each(|_| drop(s.spawn(client))));
    }

    #[test]
    #[ignore = "measures the whole process, so it runs alone: cargo zigbuild's test, for a musl target, with -- --ignored memory::"]
    fn answering_requests_keeps_no_memory() {
        requests(100);
        let before = used();
        requests(400);
        let kept = used().saturating_sub(before);
        assert!(kept < 8_000, "3,200 requests kept {kept} kB");
    }
}
