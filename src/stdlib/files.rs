//! Files and folders, for the module `fs`.
//!
//! The program works on them itself while it has nothing else to do. If other tasks could run meanwhile,
//! a thread does it instead, and rings the bell when it is done.

use crate::bell::bell;
use crate::builtins::result;
use crate::deep::share;
use crate::glob::Glob;
use crate::ir::FileOp as Op;
use crate::types::IntTy;
use crate::value::{Value, Waiter};
use std::borrow::Cow;
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use tokio::task::AbortHandle;

/// How many threads there are at most. The others wait until one is free.
const THREADS: usize = 64;
/// How many symbolic links can follow each other, as in Linux.
const MAX_LINKS: usize = 40;

/// Why something failed, in the order of `fs.ErrorKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    NotFound,
    AlreadyExists,
    NotAllowed,
    IsDir,
    NotDir,
    NotEmpty,
    NotText,
    NoSpace,
    BadPattern,
    Other,
}

/// What is at a path, in the order of `fs.Kind`.
#[derive(Clone, Copy, Debug)]
enum What {
    File,
    Dir,
    Other,
}

/// What a program wants to do.
pub struct Job<'a> {
    pub op: Op,
    pub path: Cow<'a, str>,
    /// The other path, for what has two.
    pub to: Cow<'a, str>,
    pub data: Cow<'a, [u8]>,
    /// Whether to replace what is at the path that it makes.
    pub overwrite: bool,
    /// The permissions of what it makes. Without them, the system decides.
    pub mode: Option<u32>,
    /// The new user and group. Without one, that stays.
    pub ids: (Option<u32>, Option<u32>),
}

pub enum Done {
    Nothing,
    Bool(bool),
    Text(String),
    Bytes(Vec<u8>),
    Info(Info),
    List(Vec<Info>),
}

pub struct Info {
    name: String,
    path: String,
    what: What,
    link: bool,
    size: u64,
    /// In nanoseconds since 1970.
    modified: i128,
    rights: Rights,
}

/// Who can do what with a file. Only Unix knows this.
#[derive(Clone, Copy, Default)]
struct Rights {
    mode: u32,
    uid: u32,
    gid: u32,
}

#[cfg(unix)]
impl Rights {
    fn of(m: &Metadata) -> Rights {
        use std::os::unix::fs::MetadataExt;
        Rights {
            // Without the kind of file, and what only counts for programs and shared folders.
            mode: m.mode() & 0o777,
            uid: m.uid(),
            gid: m.gid(),
        }
    }
}

#[cfg(not(unix))]
impl Rights {
    fn of(_: &Metadata) -> Rights {
        Rights::default()
    }
}

#[cfg(unix)]
fn permissions(mode: u32) -> Option<Permissions> {
    Some(std::os::unix::fs::PermissionsExt::from_mode(mode))
}

#[cfg(not(unix))]
fn permissions(_: u32) -> Option<Permissions> {
    None
}

#[derive(Debug)]
pub struct Failure {
    kind: Kind,
    path: String,
    message: String,
}

pub type Outcome = Result<Done, Failure>;

/// Why something failed, with what is wrong with which path, before it becomes a `Failure`.
#[derive(Debug)]
struct Wrong {
    kind: Kind,
    /// Whether it is the second path.
    second: bool,
    why: String,
}

type R<T> = Result<T, Wrong>;

impl Wrong {
    fn new(kind: Kind, why: impl Into<String>) -> Wrong {
        Wrong {
            kind,
            second: false,
            why: why.into(),
        }
    }

    fn at_second(self) -> Wrong {
        Wrong { second: true, ..self }
    }
}

/// What the system says about this path.
fn wrong(path: &Path, e: &io::Error) -> Wrong {
    let folder_missing = || match folder_of(path) {
        folder if path.file_name().is_some() && !folder.exists() => {
            format!("there is no folder `{}`", folder.display())
        }
        _ => "there is no such file or folder".into(),
    };
    let (kind, why) = match e.kind() {
        ErrorKind::NotFound => (Kind::NotFound, folder_missing()),
        ErrorKind::AlreadyExists => (Kind::AlreadyExists, format!("`{}` exists already", path.display())),
        // What some systems say about a folder where they want a file.
        ErrorKind::PermissionDenied if path.is_dir() && fs::read_dir(path).is_ok() => return is_dir(path),
        ErrorKind::PermissionDenied => (Kind::NotAllowed, "permission denied".into()),
        ErrorKind::ReadOnlyFilesystem => (Kind::NotAllowed, "the disk is read-only".into()),
        ErrorKind::IsADirectory => return is_dir(path),
        ErrorKind::NotADirectory => return not_dir(path),
        ErrorKind::DirectoryNotEmpty => (Kind::NotEmpty, format!("the folder `{}` is not empty", path.display())),
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => (Kind::NoSpace, "the disk is full".into()),
        _ => (Kind::Other, e.to_string()),
    };
    Wrong::new(kind, why)
}

fn is_dir(path: &Path) -> Wrong {
    Wrong::new(Kind::IsDir, format!("`{}` is a folder", path.display()))
}

fn not_dir(path: &Path) -> Wrong {
    let why = match fs::symlink_metadata(path) {
        Ok(_) => format!("`{}` is not a folder", path.display()),
        Err(_) => "a part of the path is not a folder".into(),
    };
    Wrong::new(Kind::NotDir, why)
}

trait At<T> {
    /// Adds the path that an error is about.
    fn at(self, path: &Path) -> R<T>;
}

impl<T> At<T> for io::Result<T> {
    fn at(self, path: &Path) -> R<T> {
        self.map_err(|e| wrong(path, &e))
    }
}

/// The folder that a path is in.
fn folder_of(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

// ---- the functions ----

/// Does it, and takes as long as the disk needs.
pub fn run(job: &Job) -> Outcome {
    let (path, to) = (Path::new(&*job.path), Path::new(&*job.to));
    let done = match job.op {
        Op::Read => read_text(path).map(Done::Text),
        Op::ReadBin => fs::read(path).at(path).map(Done::Bytes),
        Op::Write => replace(path, job.overwrite, job.mode.and_then(permissions), None, |f| {
            f.write_all(&job.data)
        })
        .map(|()| Done::Nothing),
        Op::Append => append(path, &job.data).map(|()| Done::Nothing),
        Op::List => list(path).map(Done::List),
        Op::Glob => return find(&job.path).map(Done::List),
        Op::Info => info(path, &job.path).at(path).map(Done::Info),
        Op::Exists => Ok(Done::Bool(path.exists())),
        Op::Resolve => resolve(path).map(Done::Text),
        Op::Copy => copy(path, to, job.overwrite).map(|()| Done::Nothing),
        Op::Move => rename(path, to, job.overwrite).map(|()| Done::Nothing),
        Op::MakeDir => make_dir(path, job.mode).map(|()| Done::Nothing),
        Op::Chmod => chmod(path, job.mode.unwrap_or(0)).map(|()| Done::Nothing),
        Op::Chown => chown(path, job.ids).map(|()| Done::Nothing),
        Op::Remove => remove(path).map(|()| Done::Nothing),
        Op::RemoveDir => remove_dir(path, false).map(|()| Done::Nothing),
        Op::RemoveAll => remove_dir(path, true).map(|()| Done::Nothing),
    };
    done.map_err(|w| {
        let does = match job.op {
            Op::Read | Op::ReadBin => "read",
            Op::Write => "write",
            Op::Append => "append to",
            Op::List | Op::Glob => "list",
            Op::Info | Op::Exists => "look at",
            Op::Resolve => "resolve",
            Op::Copy => "copy",
            Op::Move => "move",
            Op::MakeDir => "make the folder",
            Op::Chmod => "change the mode of",
            Op::Chown => "change the owner of",
            Op::Remove => "remove",
            Op::RemoveDir | Op::RemoveAll => "remove the folder",
        };
        let (to, why) = match job.op {
            Op::Copy | Op::Move => (format!(" to `{}`", job.to), w.why),
            // There is only one that it can be about.
            _ => (String::new(), w.why.replacen(&format!("`{}` ", job.path), "it ", 1)),
        };
        Failure {
            kind: w.kind,
            path: if w.second { &job.to } else { &job.path }.to_string(),
            message: format!("cannot {does} `{}`{to}: {}", job.path, why),
        }
    })
}

fn read_text(path: &Path) -> R<String> {
    String::from_utf8(fs::read(path).at(path)?)
        .map_err(|_| Wrong::new(Kind::NotText, "it is not text in UTF-8, so only `read_bin` can read it"))
}

fn append(path: &Path, data: &[u8]) -> R<()> {
    let mut file = OpenOptions::new().append(true).create(true).open(path).at(path)?;
    file.write_all(data).at(path)
}

/// Where a symbolic link leads, also if there is nothing. Any other path stays as it is.
fn follow(path: &Path) -> PathBuf {
    let mut path = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        match fs::read_link(&path) {
            Ok(to) => path = folder_of(&path).join(to),
            Err(_) => break,
        }
    }
    path
}

/// Where something really is, from `/` on and without any link.
fn resolve(path: &Path) -> R<String> {
    let real = fs::canonicalize(path).map_err(|e| match e.kind() {
        ErrorKind::NotFound if path.is_symlink() => Wrong::new(Kind::NotFound, "it is a link that leads nowhere"),
        _ => wrong(path, &e),
    })?;
    // One with other characters in the place of the wrong ones would lead somewhere else.
    real.into_os_string()
        .into_string()
        .map_err(|_| Wrong::new(Kind::Other, "the name of what it leads to is not valid UTF-8"))
}

/// A new file that takes the place of another one once all is in it. Until then, dropping it removes it.
struct New {
    path: PathBuf,
    done: bool,
}

impl New {
    fn create(folder: &Path, private: bool) -> io::Result<(New, File)> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        loop {
            // The name of the other one may be too long to add something to it.
            let mut random = [0; 8];
            getrandom::fill(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
            let path = folder.join(format!(".cardinal-{:016x}.tmp", u64::from_ne_bytes(random)));
            match options.open(&path) {
                Ok(file) => return Ok((New { path, done: false }, file)),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for New {
    fn drop(&mut self) {
        if !self.done {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Gives the new file the owner of the old one, as far as the system lets this user do it.
#[cfg(unix)]
fn keep_owner(old: &Metadata, new: &File) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, fchown};
    let now = new.metadata()?;
    if now.uid() != old.uid() && fchown(new, Some(old.uid()), Some(old.gid())).is_ok() {
        return Ok(());
    }
    if now.gid() != old.gid() {
        let _ = fchown(new, None, Some(old.gid()));
    }
    Ok(())
}

#[cfg(not(unix))]
fn keep_owner(_: &Metadata, _: &File) -> io::Result<()> {
    Ok(())
}

/// Moves something to a path where nothing is yet. It fails if there is, also if that appears meanwhile.
fn rename_new(from: &Path, to: &Path, is_dir: bool) -> io::Result<()> {
    if is_dir {
        // An empty folder can be replaced in one step.
        fs::create_dir(to)?;
        return fs::rename(from, to).inspect_err(|_| drop(fs::remove_dir(to)));
    }
    match fs::hard_link(from, to) {
        Ok(()) => return fs::remove_file(from).inspect_err(|_| drop(fs::remove_file(to))),
        Err(e) => match e.kind() {
            ErrorKind::AlreadyExists | ErrorKind::NotFound | ErrorKind::CrossesDevices => return Err(e),
            // Some disks have no hard links, and some systems refuse them for the files of others.
            _ => {}
        },
    }
    OpenOptions::new().write(true).create_new(true).open(to)?;
    fs::rename(from, to).inspect_err(|_| drop(fs::remove_file(to)))
}

/// Has `write` make the content of a file, which has either all of it afterwards or what it had before. One
/// gets the permissions `always`, or else those that it had, or if it is new `usual`, or those that the system
/// gives. Without `overwrite`, there must be
/// nothing at the path, not even a link that leads nowhere.
fn replace(
    path: &Path,
    overwrite: bool,
    always: Option<Permissions>,
    usual: Option<Permissions>,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> R<()> {
    if !overwrite && fs::symlink_metadata(path).is_ok() {
        // `rename_new` finds out too, but only after all of it was written.
        return Err(wrong(path, &ErrorKind::AlreadyExists.into()));
    }
    let target = if overwrite { follow(path) } else { path.to_path_buf() };
    let old = match fs::metadata(&target) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(wrong(path, &e)),
    };
    if let Some(old) = &old {
        if old.is_dir() {
            return Err(is_dir(path));
        }
        // The swap would also replace a file that this user must not write to.
        let mut file = OpenOptions::new().write(true).open(&target).at(path)?;
        if !old.is_file() {
            // Such as `/dev/null`.
            return write(&mut file).at(path);
        }
    } else if path.as_os_str().is_empty() {
        return Err(Wrong::new(Kind::NotFound, "the path is empty"));
    } else if target.as_os_str().as_encoded_bytes().ends_with(b"/") {
        return Err(Wrong::new(Kind::IsDir, "only the path of a folder ends in `/`"));
    }

    let folder = folder_of(&target);
    let permissions = always.or(old.as_ref().map(Metadata::permissions)).or(usual);
    // Nobody else must see what is in it before it has its permissions.
    let (mut new, mut file) = New::create(folder, permissions.is_some()).map_err(|e| match e.kind() {
        ErrorKind::PermissionDenied => Wrong::new(
            Kind::NotAllowed,
            format!("permission denied for new files in the folder `{}`", folder.display()),
        ),
        _ => wrong(&target, &e),
    })?;
    write(&mut file).at(path)?;
    if let Some(old) = &old {
        keep_owner(old, &file).at(path)?;
    }
    if let Some(p) = permissions {
        file.set_permissions(p).at(path)?;
    }
    if old.is_some() {
        // Otherwise the swap may reach the disk before the content does, and a power cut then leaves neither.
        file.sync_all().at(path)?;
    }
    drop(file);
    match overwrite {
        true => fs::rename(&new.path, &target),
        false => rename_new(&new.path, &target, false),
    }
    .at(path)?;
    new.done = true;
    Ok(())
}

fn copy(from: &Path, to: &Path, overwrite: bool) -> R<()> {
    let old = fs::metadata(from).at(from)?;
    if old.is_dir() {
        return Err(is_dir(from));
    }
    let mut source = File::open(from).at(from)?;
    let permissions = old.is_file().then(|| old.permissions());
    replace(to, overwrite, None, permissions, |f| io::copy(&mut source, f).map(drop)).map_err(Wrong::at_second)
}

fn rename(from: &Path, to: &Path, overwrite: bool) -> R<()> {
    let old = fs::symlink_metadata(from).at(from)?;
    let renamed = match overwrite {
        true => fs::rename(from, to),
        false => rename_new(from, to, old.is_dir()),
    };
    match renamed {
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {}
        r => return r.at(to).map_err(Wrong::at_second),
    }
    if !old.is_file() {
        return Err(Wrong::new(Kind::Other, "only a file can be moved to another disk"));
    }
    copy(from, to, overwrite)?;
    if let (Ok(time), Ok(file)) = (old.modified(), OpenOptions::new().write(true).open(to)) {
        let _ = file.set_modified(time);
    }
    fs::remove_file(from).at(from)
}

/// Changes who can do what with it.
#[cfg(unix)]
fn chmod(path: &Path, mode: u32) -> R<()> {
    use std::os::unix::fs::MetadataExt;
    let there = fs::metadata(path).at(path)?;
    // What else a folder has, such as that new files get its group, does not show in `fs.Info`. So it stays, as
    // with the command `chmod`.
    let more = if there.is_dir() { there.mode() & 0o7000 } else { 0 };
    let to = std::os::unix::fs::PermissionsExt::from_mode(more | mode);
    fs::set_permissions(path, to).map_err(|e| only_for(path, &e, "only its owner and root can do this"))
}

/// Gives it to another user or group.
#[cfg(unix)]
fn chown(path: &Path, (uid, gid): (Option<u32>, Option<u32>)) -> R<()> {
    let who = if uid.is_some() {
        "only root can give it to another user"
    } else {
        "only root and its owner can do this, and the owner has to be in the new group"
    };
    std::os::unix::fs::chown(path, uid, gid).map_err(|e| only_for(path, &e, who))
}

/// As `wrong`, but says who may do it if this user may not.
#[cfg(unix)]
fn only_for(path: &Path, e: &io::Error, who: &str) -> Wrong {
    match e.kind() {
        ErrorKind::PermissionDenied => Wrong::new(Kind::NotAllowed, format!("permission denied, {who}")),
        _ => wrong(path, e),
    }
}

#[cfg(not(unix))]
fn chmod(path: &Path, _: u32) -> R<()> {
    Err(wrong(path, &ErrorKind::Unsupported.into()))
}

#[cfg(not(unix))]
fn chown(path: &Path, _: (Option<u32>, Option<u32>)) -> R<()> {
    Err(wrong(path, &ErrorKind::Unsupported.into()))
}

/// Makes one folder, which has exactly this mode from the start.
fn make_one(path: &Path, mode: Option<u32>) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    if let Some(mode) = mode {
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, mode);
    }
    match builder.create(path) {
        Err(e) if e.kind() == ErrorKind::AlreadyExists && path.is_dir() => return Ok(()),
        r => r?,
    }
    // The system may have left something out.
    match mode.and_then(permissions) {
        Some(p) => fs::set_permissions(path, p),
        None => Ok(()),
    }
}

fn make_dir(path: &Path, mode: Option<u32>) -> R<()> {
    if path.as_os_str().is_empty() {
        return Err(Wrong::new(Kind::NotFound, "the path is empty"));
    }
    let around = fs::create_dir_all(folder_of(path)).map_err(|e| match e.kind() {
        // One of them is a file.
        ErrorKind::AlreadyExists => ErrorKind::NotADirectory.into(),
        _ => e,
    });
    let made = around.and_then(|()| make_one(path, mode));
    made.at(path).map_err(|w| match w.kind {
        Kind::AlreadyExists => Wrong::new(w.kind, "there is a file with this name"),
        _ => w,
    })
}

fn remove(path: &Path) -> R<()> {
    if fs::symlink_metadata(path).at(path)?.is_dir() {
        return Err(Wrong::new(
            Kind::IsDir,
            "it is a folder, which only `remove_dir` removes",
        ));
    }
    fs::remove_file(path).at(path)
}

fn remove_dir(path: &Path, all: bool) -> R<()> {
    let there = fs::symlink_metadata(path).at(path)?;
    if there.is_symlink() {
        return Err(Wrong::new(
            Kind::NotDir,
            "it is a symbolic link, which `remove` removes",
        ));
    }
    if !there.is_dir() {
        return Err(not_dir(path));
    }
    if all {
        return fs::remove_dir_all(path).at(path);
    }
    fs::remove_dir(path).at(path).map_err(|w| match w.kind {
        Kind::NotEmpty => Wrong {
            why: "it is not empty, and only `all: true` removes what is in it too".into(),
            ..w
        },
        _ => w,
    })
}

fn info(path: &Path, shown: &str) -> io::Result<Info> {
    let own = fs::symlink_metadata(path)?;
    let link = own.is_symlink();
    let there = if link { fs::metadata(path)? } else { own };
    Ok(info_of(path, shown, link, &there))
}

fn info_of(path: &Path, shown: &str, link: bool, m: &Metadata) -> Info {
    let what = match m {
        m if m.is_file() => What::File,
        m if m.is_dir() => What::Dir,
        _ => What::Other,
    };
    let nanos = |t: std::time::SystemTime| match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    };
    Info {
        name: path
            .file_name()
            .map_or(shown.into(), |n| n.to_string_lossy().into_owned()),
        path: shown.into(),
        what,
        link,
        size: if m.is_file() { m.len() } else { 0 },
        // Some disks do not know it.
        modified: m.modified().map_or(0, nanos),
        rights: Rights::of(m),
    }
}

/// What is at a path in a folder, also if it is a link that leads nowhere. Gives nothing if another program has
/// removed it since.
fn info_in(path: &Path) -> Option<Info> {
    let own = fs::symlink_metadata(path).ok()?;
    let link = own.is_symlink();
    let there = if link { fs::metadata(path).unwrap_or(own) } else { own };
    Some(info_of(path, &path.to_string_lossy(), link, &there))
}

fn find(pattern: &str) -> Result<Vec<Info>, Failure> {
    let failure = |w: Wrong, path: &str| Failure {
        kind: w.kind,
        path: path.into(),
        message: format!("cannot look for `{pattern}`: {}", w.why),
    };
    let glob = Glob::parse(pattern).map_err(|why| failure(Wrong::new(Kind::BadPattern, why), pattern))?;
    let paths = glob.find().map_err(|(path, e)| {
        let mut w = wrong(&path, &e);
        w.why += &format!(" for `{}`", path.display());
        failure(w, &path.to_string_lossy())
    })?;
    Ok(paths.iter().filter_map(|p| info_in(p)).collect())
}

fn list(folder: &Path) -> R<Vec<Info>> {
    let mut all = vec![];
    for entry in fs::read_dir(folder).at(folder)? {
        let name = entry.at(folder)?.file_name();
        // As `/` of an `fs.Path` does it.
        let around = if folder == Path::new(".") {
            Path::new("")
        } else {
            folder
        };
        all.extend(info_in(&around.join(name)));
    }
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

// ---- values ----

impl Info {
    fn value(self) -> Value {
        Value::Tuple(share(vec![
            Value::str(self.name),
            Value::str(self.path),
            Value::int(IntTy::Int, self.what as i128),
            Value::Bool(self.link),
            Value::int(IntTy::Int, self.size as i128),
            Value::Instant(Rc::new(self.modified)),
            Value::int(IntTy::Int, self.rights.mode as i128),
            Value::int(IntTy::Int, self.rights.uid as i128),
            Value::int(IntTy::Int, self.rights.gid as i128),
        ]))
    }
}

/// What the function of `fs.card` gives.
pub fn value(outcome: Outcome) -> Value {
    result(match outcome {
        Ok(Done::Bool(b)) => return Value::Bool(b),
        Ok(Done::Nothing) => Ok(Value::Unit),
        Ok(Done::Text(s)) => Ok(Value::str(s)),
        Ok(Done::Bytes(b)) => Ok(Value::bin(b)),
        Ok(Done::Info(i)) => Ok(i.value()),
        Ok(Done::List(all)) => Ok(Value::arr(all.into_iter().map(Info::value).collect())),
        Err(f) => Err(Value::Tuple(share(vec![
            Value::int(IntTy::Int, f.kind as i128),
            Value::str(f.path),
            Value::str(f.message),
        ]))),
    })
}

// ---- threads ----

/// Works for the tasks of a program. Other work that can only block a thread goes here too.
#[derive(Default)]
pub struct Files {
    /// Those whose work is done. All work that is not has it too.
    done: Arc<Mutex<Vec<Waiter>>>,
}

/// Work that a thread does. Dropping it gives it up, unless it has begun.
pub struct Pending<T = Outcome> {
    outcome: oneshot::Receiver<T>,
    work: AbortHandle,
}

impl<T> Pending<T> {
    /// What came out of it, or nothing if it was given up.
    pub fn take(&mut self) -> Option<T> {
        self.outcome.try_recv().ok()
    }
}

impl Pending {
    pub fn outcome(&mut self) -> Outcome {
        self.take().unwrap_or_else(|| {
            Err(Failure {
                kind: Kind::Other,
                path: String::new(),
                message: "the work on a file was given up".into(),
            })
        })
    }
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        self.work.abort();
    }
}

/// Lets a task go on when it is dropped, so also if the work ends in some other way.
struct Wake {
    done: Arc<Mutex<Vec<Waiter>>>,
    waiter: Waiter,
}

impl Drop for Wake {
    fn drop(&mut self) {
        self.done.lock().expect("nothing here panics").push(self.waiter);
        bell().ring();
    }
}

fn threads() -> Option<&'static Runtime> {
    static RUNTIME: OnceLock<Option<Runtime>> = OnceLock::new();
    let start = || {
        let mut b = tokio::runtime::Builder::new_current_thread();
        b.thread_name("files").max_blocking_threads(THREADS).build().ok()
    };
    RUNTIME.get_or_init(start).as_ref()
}

impl Files {
    /// Has a thread do it, and then that task can go on. Gives nothing if there can be no threads.
    pub fn start(&self, job: &Job, waiter: Waiter) -> Option<Pending> {
        let job = Job {
            op: job.op,
            path: job.path.to_string().into(),
            to: job.to.to_string().into(),
            data: job.data.to_vec().into(),
            overwrite: job.overwrite,
            mode: job.mode,
            ids: job.ids,
        };
        self.start_other(waiter, move || run(&job))
    }

    /// The same for work of any kind.
    pub fn start_other<T: Send + 'static>(
        &self,
        waiter: Waiter,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<Pending<T>> {
        let threads = threads()?;
        let (sender, outcome) = oneshot::channel();
        let wake = Wake {
            done: Arc::clone(&self.done),
            waiter,
        };
        let handle = threads.spawn_blocking(move || {
            let _wake = wake;
            let _ = sender.send(work());
        });
        Some(Pending {
            outcome,
            work: handle.abort_handle(),
        })
    }

    /// Those whose work is done since the last call.
    pub fn done(&self) -> Vec<Waiter> {
        std::mem::take(&mut self.done.lock().expect("nothing here panics"))
    }

    /// Whether there is work that is not done, or whose task does not know it yet.
    pub fn busy(&self) -> bool {
        Arc::strong_count(&self.done) > 1 || !self.done.lock().expect("nothing here panics").is_empty()
    }
}
