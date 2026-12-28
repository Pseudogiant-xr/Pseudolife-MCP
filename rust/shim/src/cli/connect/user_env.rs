//! The Windows variables of this user (`HKCU\Environment`) and of the whole
//! computer (Machine scope), which every new process inherits. `connect` reads
//! them and never changes them: each app's own entry names its address and its
//! login. Elsewhere every read is `None`.
use std::{cell::RefCell, rc::Rc};

/// A registry string value: its type (`REG_SZ` or `REG_EXPAND_SZ`) and data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Value {
    pub kind: String,
    pub data: String,
}

impl Value {
    /// The value as a new process gets it: Windows fills `%NAME%` in where
    /// the type says so.
    pub(super) fn filled(&self) -> String {
        if self.kind != "REG_EXPAND_SZ" {
            return self.data.clone();
        }
        let mut parts = self.data.split('%');
        let mut text = parts.next().unwrap_or_default().to_owned();
        while let Some(name) = parts.next() {
            match (parts.next(), std::env::var(name)) {
                (Some(rest), Ok(value)) => {
                    text.push_str(&value);
                    text.push_str(rest);
                }
                (rest, _) => {
                    text.push('%');
                    text.push_str(name);
                    if let Some(rest) = rest {
                        text.push('%');
                        text.push_str(rest);
                    }
                }
            }
        }
        text
    }
}

pub(super) trait Backend {
    fn user(&self, name: &str) -> Result<Option<Value>, String>;
    fn machine(&self, name: &str) -> Result<Option<Value>, String>;
}

thread_local! {
    static OVERRIDE: RefCell<Option<Rc<dyn Backend>>> = const { RefCell::new(None) };
}

/// The backend in use: the registry, or a test's fake.
pub(super) fn backend() -> Rc<dyn Backend> {
    OVERRIDE
        .with(|slot| slot.borrow().clone())
        .unwrap_or_else(|| Rc::new(Registry))
}

#[cfg(test)]
pub(super) fn with_backend<T>(backend: Rc<dyn Backend>, run: impl FnOnce() -> T) -> T {
    OVERRIDE.with(|slot| *slot.borrow_mut() = Some(backend));
    let result = run();
    OVERRIDE.with(|slot| *slot.borrow_mut() = None);
    result
}

struct Registry;

impl Backend for Registry {
    fn user(&self, name: &str) -> Result<Option<Value>, String> {
        #[cfg(windows)]
        {
            registry::query(false, name)
        }
        #[cfg(not(windows))]
        {
            let _ = name;
            Ok(None)
        }
    }

    fn machine(&self, name: &str) -> Result<Option<Value>, String> {
        #[cfg(windows)]
        {
            registry::query(true, name)
        }
        #[cfg(not(windows))]
        {
            let _ = name;
            Ok(None)
        }
    }
}

/// The two environment keys, read only.
#[cfg(windows)]
#[allow(unsafe_code)]
mod registry {
    use super::Value;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, REG_EXPAND_SZ, REG_SZ,
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };

    const USER: &str = "Environment";
    const MACHINE: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn why(step: &str, code: u32) -> String {
        format!(
            "{step} failed: {}",
            std::io::Error::from_raw_os_error(code.cast_signed())
        )
    }

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: the key was opened here and is closed once.
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn read(key: &Key, name: &str) -> Result<Option<Value>, String> {
        let name = wide(name);
        let mut data = vec![0_u16; 1024];
        loop {
            let mut kind = 0;
            let mut size = u32::try_from(data.len() * 2).map_err(|error| error.to_string())?;
            // SAFETY: `name` ends in NUL, `data` has `size` bytes, and every
            // pointer outlives the call.
            let code = unsafe {
                RegQueryValueExW(
                    key.0,
                    name.as_ptr(),
                    null(),
                    &mut kind,
                    data.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            let units = (size as usize).div_ceil(2);
            match code {
                ERROR_SUCCESS => {
                    let kind = match kind {
                        REG_SZ => "REG_SZ",
                        REG_EXPAND_SZ => "REG_EXPAND_SZ",
                        // Windows gives a process only text.
                        _ => return Ok(None),
                    };
                    let text = data.get(..units).unwrap_or(&data);
                    let text = text.split(|unit| *unit == 0).next().unwrap_or_default();
                    return Ok(Some(Value {
                        kind: kind.to_owned(),
                        data: String::from_utf16(text)
                            .map_err(|_| "a value is not Unicode text".to_owned())?,
                    }));
                }
                ERROR_FILE_NOT_FOUND => return Ok(None),
                ERROR_MORE_DATA if units > data.len() => data.resize(units, 0),
                code => return Err(why("reading a value", code)),
            }
        }
    }

    pub(super) fn query(machine: bool, name: &str) -> Result<Option<Value>, String> {
        let (root, path) = if machine {
            (HKEY_LOCAL_MACHINE, MACHINE)
        } else {
            (HKEY_CURRENT_USER, USER)
        };
        let path = wide(path);
        let mut key = null_mut();
        // SAFETY: `path` ends in NUL, and both pointers outlive the call.
        match unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_QUERY_VALUE, &mut key) } {
            ERROR_SUCCESS => read(&Key(key), name),
            ERROR_FILE_NOT_FOUND => Ok(None),
            code => Err(why("opening the environment key", code)),
        }
    }
}

/// The real registry, only read.
#[cfg(all(test, windows))]
mod registry_tests {
    use super::*;

    #[test]
    fn the_registry_is_read_with_the_kind_of_each_value() {
        let path = Registry.machine("Path").unwrap().unwrap();
        assert!(!path.data.is_empty());
        assert!(!path.filled().is_empty());
        let none = format!("PSEUDOLIFE_CONNECT_TEST_{}", uuid::Uuid::new_v4().simple());
        assert_eq!(Registry.user(&none), Ok(None));
        assert_eq!(Registry.machine(&none), Ok(None));
    }
}
