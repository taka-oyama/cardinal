//! Users and groups of the system, for the module `os`.
//!
//! The C library is asked, not `/etc/passwd`, as users can also come from elsewhere, such as LDAP. That may take
//! long, so a thread does it if other tasks could run meanwhile, as for files.

use crate::builtins::option;
use crate::deep::share;
use crate::types::IntTy;
use crate::value::Value;
use std::io::{Error, ErrorKind};

/// Who to look for.
#[derive(Clone, Debug)]
pub enum Who {
    Name(String),
    /// Any number, also one that no user can have.
    Id(i64),
}

#[derive(Clone, Debug)]
pub struct Job {
    pub group: bool,
    pub who: Who,
}

/// A user or a group.
#[derive(Debug, PartialEq, Eq)]
pub struct Account {
    name: String,
    id: u32,
    /// The main group and the home folder, which only users have.
    user: Option<(u32, String)>,
}

/// Nothing if there is none. An error says that the system could not tell.
pub type Outcome = Result<Option<Account>, String>;

/// Looks for it, and takes as long as the system needs.
pub fn run(job: &Job) -> Outcome {
    let what = if job.group { "group" } else { "user" };
    let shown = match &job.who {
        Who::Name(name) => format!("{what} `{name}`"),
        Who::Id(id) => format!("{what} with the number {id}"),
    };
    unix::find(job).map_err(|e| format!("cannot look up the {shown}: {e}"))
}

/// What the function of `os.card` gets.
pub fn value(found: Option<Account>) -> Value {
    option(found.map(|a| {
        let id = |id: u32| Value::int(IntTy::Int, id as i128);
        let mut parts = vec![Value::str(a.name), id(a.id)];
        if let Some((gid, home)) = a.user {
            parts.extend([id(gid), Value::str(home)]);
        }
        Value::Tuple(share(parts))
    }))
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::ffi::{CStr, CString, c_char, c_int};
    use std::mem::MaybeUninit;
    use std::ptr::null_mut;

    /// Where the texts go, at first and at most. A group with many members needs a lot.
    const SPACE: usize = 1 << 10;
    const MAX_SPACE: usize = 1 << 26;

    pub fn find(job: &Job) -> Result<Option<Account>, Error> {
        match &job.who {
            Who::Name(name) => {
                // No name has a zero byte in it.
                let Ok(name) = CString::new(name.as_str()) else {
                    return Ok(None);
                };
                let name = name.as_ptr();
                // SAFETY: `name` ends in a zero byte and lives until the end of this block, and `ask` gives
                // pointers that are right for these.
                if job.group {
                    ask(|a, b, n, r| unsafe { libc::getgrnam_r(name, a, b, n, r) }, group)
                } else {
                    ask(|a, b, n, r| unsafe { libc::getpwnam_r(name, a, b, n, r) }, user)
                }
            }
            Who::Id(id) => {
                let Ok(id) = u32::try_from(*id) else {
                    return Ok(None);
                };
                // SAFETY: `ask` gives pointers that are right for these.
                if job.group {
                    ask(|a, b, n, r| unsafe { libc::getgrgid_r(id, a, b, n, r) }, group)
                } else {
                    ask(|a, b, n, r| unsafe { libc::getpwuid_r(id, a, b, n, r) }, user)
                }
            }
        }
    }

    /// Calls one of these functions, which all work in the same way, with more and more space until it is enough.
    /// It gets where the entry goes, where its texts go, how many bytes those can have, and where to note the entry
    /// if there is one.
    pub fn ask<T>(
        call: impl Fn(*mut T, *mut c_char, usize, *mut *mut T) -> c_int,
        read: impl Fn(&T) -> Result<Account, Error>,
    ) -> Result<Option<Account>, Error> {
        let mut space = vec![0u8; SPACE];
        loop {
            let mut entry = MaybeUninit::<T>::uninit();
            let mut found = null_mut();
            match call(entry.as_mut_ptr(), space.as_mut_ptr().cast(), space.len(), &mut found) {
                // SAFETY: if there is one, it points to `entry`, which is filled then, and its texts are in `space`.
                0 => return unsafe { found.as_ref() }.map(&read).transpose(),
                libc::EINTR => {}
                libc::ERANGE if space.len() < MAX_SPACE => space = vec![0; space.len() * 2],
                // What systems give if there is none, or if they have no list of users at all, as in small containers.
                libc::ENOENT | libc::ESRCH => return Ok(None),
                e => return Err(Error::from_raw_os_error(e)),
            }
        }
    }

    fn user(u: &libc::passwd) -> Result<Account, Error> {
        Ok(Account {
            name: text(u.pw_name, "name")?,
            id: u.pw_uid,
            user: Some((u.pw_gid, text(u.pw_dir, "home folder")?)),
        })
    }

    fn group(g: &libc::group) -> Result<Account, Error> {
        Ok(Account {
            name: text(g.gr_name, "name")?,
            id: g.gr_gid,
            user: None,
        })
    }

    fn text(p: *const c_char, what: &str) -> Result<String, Error> {
        if p.is_null() {
            return Ok(String::new());
        }
        // SAFETY: the system gives texts that end in a zero byte, and `ask` keeps them until they are read.
        let text = unsafe { CStr::from_ptr(p) }.to_bytes();
        String::from_utf8(text.to_vec()).map_err(|_| {
            let why = format!("its {what}, \"{}\", is not valid UTF-8", text.escape_ascii());
            Error::new(ErrorKind::InvalidData, why)
        })
    }
}

#[cfg(not(unix))]
mod unix {
    use super::*;

    pub fn find(_: &Job) -> Result<Option<Account>, Error> {
        Err(Error::new(ErrorKind::Unsupported, "this system is not supported"))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn by_name(name: &str) -> Job {
        Job {
            group: false,
            who: Who::Name(name.into()),
        }
    }

    #[test]
    fn what_the_system_answers() {
        let ask = |answer: i32| unix::ask(|_: *mut u8, _, _, _| answer, |_| unreachable!("there is none"));
        for none in [0, libc::ENOENT, libc::ESRCH] {
            assert_eq!(ask(none).unwrap(), None);
        }
        for broken in [libc::EIO, libc::EMFILE, libc::ERANGE] {
            assert_eq!(ask(broken).unwrap_err().raw_os_error(), Some(broken));
        }
    }

    #[test]
    fn more_space_and_another_try() {
        let calls = Cell::new(0);
        let account = || Account {
            name: "many".into(),
            id: 7,
            user: None,
        };
        let found = unix::ask(
            |entry: *mut u8, _, space, found| {
                calls.set(calls.get() + 1);
                match space {
                    _ if calls.get() == 1 => libc::EINTR,
                    ..100_000 => libc::ERANGE,
                    _ => {
                        // SAFETY: both pointers are to variables of `ask`.
                        unsafe {
                            entry.write(7);
                            found.write(entry);
                        }
                        0
                    }
                }
            },
            |id| {
                assert_eq!(*id, 7);
                Ok(account())
            },
        );
        assert_eq!(found.unwrap(), Some(account()));
        // One that was interrupted, and 1, 2, 4 .. 128 KiB.
        assert_eq!(calls.get(), 9);
    }

    #[test]
    fn names_that_no_user_has() {
        for name in ["", "a\0b", "0", "no such user"] {
            assert_eq!(run(&by_name(name)), Ok(None), "{name:?}");
        }
        for group in [false, true] {
            for id in [-1, 1 << 32, i64::MIN] {
                assert_eq!(
                    run(&Job {
                        group,
                        who: Who::Id(id)
                    }),
                    Ok(None),
                    "{id}"
                );
            }
        }
    }
}
