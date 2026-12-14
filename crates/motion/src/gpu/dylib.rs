//! 运行时动态库加载（dlopen / LoadLibraryW），用于可选的厂商库，编译期不产生依赖。

use std::ffi::{CStr, c_void};
use std::mem;

pub struct Library {
    handle: *mut c_void,
}

// 句柄只是不透明指针，dlsym/GetProcAddress 均为线程安全。
unsafe impl Send for Library {}

impl Library {
    pub fn open(name: &str) -> Option<Self> {
        let handle = sys::open(name);
        // 注意不能用 then_some：它会先构造 Self，失败时 drop 一个空句柄。
        (!handle.is_null()).then(|| Self { handle })
    }

    /// 依次尝试，返回第一个成功加载的库。
    pub fn open_first<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> Option<Self> {
        names.into_iter().find_map(|n| Self::open(n.as_ref()))
    }

    /// 查找符号并转换为函数指针。
    ///
    /// # Safety
    /// `T` 必须是与该符号真实签名一致的函数指针类型。
    pub unsafe fn sym<T: Copy>(&self, name: &CStr) -> Option<T> {
        assert_eq!(mem::size_of::<T>(), mem::size_of::<*mut c_void>());
        let p = sys::sym(self.handle, name);
        (!p.is_null()).then(|| unsafe { mem::transmute_copy::<*mut c_void, T>(&p) })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            sys::close(self.handle);
        }
    }
}

#[cfg(unix)]
mod sys {
    use std::ffi::{CStr, CString, c_void};

    pub fn open(name: &str) -> *mut c_void {
        let Ok(c) = CString::new(name) else {
            return std::ptr::null_mut();
        };
        unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) }
    }

    pub fn sym(h: *mut c_void, name: &CStr) -> *mut c_void {
        unsafe { libc::dlsym(h, name.as_ptr()) }
    }

    pub fn close(h: *mut c_void) {
        unsafe { libc::dlclose(h) };
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::{CStr, c_char, c_void};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(h: *mut c_void, name: *const c_char) -> *mut c_void;
        fn FreeLibrary(h: *mut c_void) -> i32;
    }

    pub fn open(name: &str) -> *mut c_void {
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        unsafe { LoadLibraryW(wide.as_ptr()) }
    }

    pub fn sym(h: *mut c_void, name: &CStr) -> *mut c_void {
        unsafe { GetProcAddress(h, name.as_ptr()) }
    }

    pub fn close(h: *mut c_void) {
        unsafe { FreeLibrary(h) };
    }
}

#[cfg(not(any(unix, windows)))]
mod sys {
    use std::ffi::{CStr, c_void};
    pub fn open(_: &str) -> *mut c_void {
        std::ptr::null_mut()
    }
    pub fn sym(_: *mut c_void, _: &CStr) -> *mut c_void {
        std::ptr::null_mut()
    }
    pub fn close(_: *mut c_void) {}
}

#[cfg(test)]
mod tests {
    #[test]
    fn missing_library_is_none() {
        assert!(super::Library::open("libmotion-definitely-missing.so").is_none());
    }
}
