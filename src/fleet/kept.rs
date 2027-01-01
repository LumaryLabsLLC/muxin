//! A password kept while Muxin runs: in memory of its own that the system is
//! asked not to swap out, and overwritten when it's forgotten. When the system
//! refuses the lock (it limits how much a program may lock), the password is
//! kept all the same, only overwritten.
//!
//! The copies made to use it aren't covered: the text field it was typed in
//! and the request that carries it live a moment, in ordinary memory.

use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};

use zeroize::{Zeroize, Zeroizing};

/// No `Debug`, so a password can't end up in a log.
pub struct Kept {
    ptr: *mut u8,
    len: usize,
    layout: Layout,
    locked: bool,
}

// SAFETY: its memory is its own, and only changes through `&mut self`.
unsafe impl Send for Kept {}

impl Kept {
    pub fn new(password: String) -> Kept {
        // Wiped once it's copied.
        let password = Zeroizing::new(password);
        // Whole pages: locks don't add up, so on a page shared with another
        // password, forgetting one would unlock both.
        let page = page_size();
        let layout = Layout::from_size_align(password.len().max(1).next_multiple_of(page), page).expect("a password fits in memory");
        // SAFETY: the layout isn't empty.
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            handle_alloc_error(layout);
        }
        // Locked before the password goes in.
        let locked = lock(ptr, layout.size());
        if !locked {
            tracing::debug!("the system won't keep a password out of swap: {}", std::io::Error::last_os_error());
        }
        // SAFETY: the new memory is at least as long as the password.
        unsafe { std::ptr::copy_nonoverlapping(password.as_ptr(), ptr, password.len()) };
        Kept { ptr, len: password.len(), layout, locked }
    }

    /// A copy to use now, in ordinary memory: wiped when it's dropped.
    pub fn copy(&self) -> Zeroizing<String> {
        // SAFETY: `new` filled these bytes.
        let bytes = unsafe { std::slice::from_raw_parts(self.ptr, self.len) };
        Zeroizing::new(std::str::from_utf8(bytes).expect("copied from a String").to_string())
    }

    fn wipe(&mut self) {
        // SAFETY: as in `copy`, and `&mut self` means nobody is reading them.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }.zeroize();
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.wipe();
        if self.locked {
            unlock(self.ptr, self.layout.size());
        }
        // SAFETY: allocated in `new` with this layout, and not used after this.
        unsafe { dealloc(self.ptr, self.layout) };
    }
}

// SAFETY, for the calls below: locking and unlocking don't touch what's in
// memory, and an address the system doesn't like is an error.

#[cfg(unix)]
fn page_size() -> usize {
    // 16 KB is the largest page of the systems Muxin runs on by default.
    usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok().filter(|p| p.is_power_of_two()).unwrap_or(16 * 1024)
}

#[cfg(unix)]
fn lock(ptr: *mut u8, len: usize) -> bool {
    unsafe { libc::mlock(ptr.cast(), len) == 0 }
}

#[cfg(unix)]
fn unlock(ptr: *mut u8, len: usize) {
    unsafe { libc::munlock(ptr.cast(), len) };
}

#[cfg(windows)]
fn page_size() -> usize {
    // On x86-64 and ARM alike.
    4096
}

#[cfg(windows)]
fn lock(ptr: *mut u8, len: usize) -> bool {
    unsafe { windows_sys::Win32::System::Memory::VirtualLock(ptr.cast(), len) != 0 }
}

#[cfg(windows)]
fn unlock(ptr: *mut u8, len: usize) {
    unsafe { windows_sys::Win32::System::Memory::VirtualUnlock(ptr.cast(), len) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_comes_back_as_it_was() {
        for text in ["", "made up", "pässwörd 🔑", &"x".repeat(page_size() + 1)] {
            let kept = Kept::new(text.to_string());
            assert!(kept.locked, "{} bytes", text.len());
            assert_eq!(kept.copy().as_str(), text);
        }
    }

    #[test]
    fn it_is_wiped() {
        let mut kept = Kept::new("made up".into());
        kept.wipe();
        assert_eq!(kept.copy().as_bytes(), [0; 7]);
    }

    /// Runs itself again in a process that may lock nothing.
    #[cfg(unix)]
    #[test]
    fn a_refused_lock_still_keeps_it() {
        const CHILD: &str = "MUXIN_TEST_NO_LOCK";
        if std::env::var_os(CHILD).is_none() {
            let test = "fleet::kept::tests::a_refused_lock_still_keeps_it";
            let out = std::process::Command::new("sh")
                .args(["-c", "ulimit -l 0 && exec \"$0\" --exact \"$1\""])
                .arg(std::env::current_exe().unwrap())
                .arg(test)
                .env(CHILD, "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            // With a wrong name nothing would run, and that succeeds too.
            assert!(out.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        let kept = Kept::new("made up".into());
        // Linux lets root lock what it likes.
        if !(cfg!(target_os = "linux") && unsafe { libc::geteuid() } == 0) {
            assert!(!kept.locked);
        }
        assert_eq!(kept.copy().as_str(), "made up");
    }
}
