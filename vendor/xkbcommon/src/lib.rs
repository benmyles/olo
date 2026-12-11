extern crate libc;
#[cfg(feature = "wayland")]
extern crate memmap2;

/// Olo: libxkbcommon's functions, each a function of the same name that
/// calls the library through a table of its symbols. The library is
/// opened (`dlopen`) when one of them is first called, not linked, so a
/// program that has this crate in it starts on a system without
/// libxkbcommon (Olo's Installer, which installs it). A program that then
/// uses a keyboard without it stops there, saying which library it lacks.
#[macro_export]
#[doc(hidden)]
macro_rules! dl {
    ($(pub fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct Table {
            $($name: unsafe extern "C" fn($($ty),*) $(-> $ret)?,)*
        }

        fn table() -> &'static Table {
            static TABLE: std::sync::OnceLock<Table> = std::sync::OnceLock::new();
            TABLE.get_or_init(|| {
                let library = $crate::library();
                Table {
                    // SAFETY: each symbol is libxkbcommon's function of
                    // that name, whose C signature the field's type is.
                    $($name: unsafe { std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn($($ty),*) $(-> $ret)?>($crate::symbol(library, concat!(stringify!($name), "\0"))) },)*
                }
            })
        }

        $(
            /// # Safety
            /// As libxkbcommon's function of the same name.
            pub unsafe fn $name($($arg: $ty),*) $(-> $ret)? {
                (table().$name)($($arg),*)
            }
        )*
    };
}

/// libxkbcommon, opened once.
#[doc(hidden)]
pub fn library() -> *mut libc::c_void {
    static LIBRARY: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIBRARY.get_or_init(|| {
        // SAFETY: a NUL-terminated name; the handle is kept for good.
        let handle = unsafe { libc::dlopen(c"libxkbcommon.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            panic!("libxkbcommon.so.0 couldn't be opened ({}): install libxkbcommon", dl_error());
        }
        handle as usize
    }) as *mut libc::c_void
}

/// A symbol of `library`, by its NUL-terminated name.
#[doc(hidden)]
pub fn symbol(library: *mut libc::c_void, name: &str) -> *mut libc::c_void {
    // SAFETY: a handle dlopen returned, a NUL-terminated name.
    let found = unsafe { libc::dlsym(library, name.as_ptr().cast()) };
    if found.is_null() {
        panic!("libxkbcommon.so.0 has no {} ({}): it is older than Olo needs", name.trim_end_matches('\0'), dl_error());
    }
    found
}

fn dl_error() -> String {
    // SAFETY: dlerror's string is read before any other dl call.
    let e = unsafe { libc::dlerror() };
    if e.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(e) }.to_string_lossy().into_owned() }
}

pub mod xkb;
