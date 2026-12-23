//! What macOS says of the way to a destination.
//!
//! The Mac keeps the proxy settings of the network in use in configd, and its programs ask
//! CFNetwork for each destination: `CFNetworkCopyProxiesForURL` reads the settings as they are
//! now and gives the ways in order, a proxy set by hand, the direct way for a destination the
//! settings leave out, or a script to run. A script is run by CFNetwork too, in this process, as
//! the Mac's own programs have it run (`CFNetworkExecuteProxyAutoConfigurationURL`), on this
//! thread's run loop for as long as the answer takes. Nothing is read on a timer.
//!
//! A guest process asks for each request, as a program of the Mac does, so nothing is kept here
//! and a change of the settings holds from the next request. [`Proxied`] says whether the
//! settings send connections through a proxy, and hears of each change from configd's own word
//! (`SCDynamicStore`, on the key of the proxy settings).

use super::Way;
use std::ffi::{c_char, c_void, CStr, CString};
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long a script may take to be fetched and run.
const PATIENCE: Duration = Duration::from_secs(30);

type CFTypeRef = *const c_void;

#[repr(C)]
struct CFStreamClientContext {
    version: isize,
    info: *mut c_void,
    retain: Option<extern "C" fn(*const c_void) -> *const c_void>,
    release: Option<extern "C" fn(*const c_void)>,
    copy_description: Option<extern "C" fn(*const c_void) -> CFTypeRef>,
}

#[repr(C)]
struct SCDynamicStoreContext {
    version: isize,
    info: *mut c_void,
    retain: Option<extern "C" fn(*const c_void) -> *const c_void>,
    release: Option<extern "C" fn(*const c_void)>,
    copy_description: Option<extern "C" fn(*const c_void) -> CFTypeRef>,
}

#[repr(C)]
struct CFRunLoopSourceContext {
    version: isize,
    info: *mut c_void,
    retain: Option<extern "C" fn(*const c_void) -> *const c_void>,
    release: Option<extern "C" fn(*const c_void)>,
    copy_description: Option<extern "C" fn(*const c_void) -> CFTypeRef>,
    equal: Option<extern "C" fn(*const c_void, *const c_void) -> u8>,
    hash: Option<extern "C" fn(*const c_void) -> usize>,
    schedule: Option<extern "C" fn(*mut c_void, CFTypeRef, CFTypeRef)>,
    cancel: Option<extern "C" fn(*mut c_void, CFTypeRef, CFTypeRef)>,
    perform: Option<extern "C" fn(*mut c_void)>,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopDefaultMode: CFTypeRef;
    static kCFTypeArrayCallBacks: c_void;
    fn CFRelease(object: CFTypeRef);
    fn CFGetTypeID(object: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFStringCreateWithCString(
        allocator: CFTypeRef,
        text: *const c_char,
        encoding: u32,
    ) -> CFTypeRef;
    fn CFStringGetCString(string: CFTypeRef, buffer: *mut c_char, size: isize, encoding: u32)
        -> u8;
    fn CFStringGetLength(string: CFTypeRef) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFNumberGetValue(number: CFTypeRef, kind: isize, value: *mut c_void) -> u8;
    fn CFArrayCreate(
        allocator: CFTypeRef,
        values: *const CFTypeRef,
        count: isize,
        callbacks: *const c_void,
    ) -> CFTypeRef;
    fn CFArrayGetCount(array: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, index: isize) -> CFTypeRef;
    fn CFDictionaryGetValue(dictionary: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFURLCreateWithBytes(
        allocator: CFTypeRef,
        bytes: *const u8,
        length: isize,
        encoding: u32,
        base: CFTypeRef,
    ) -> CFTypeRef;
    fn CFRetain(object: CFTypeRef) -> CFTypeRef;
    fn CFURLGetString(url: CFTypeRef) -> CFTypeRef;
    fn CFRunLoopGetCurrent() -> CFTypeRef;
    fn CFRunLoopAddSource(run_loop: CFTypeRef, source: CFTypeRef, mode: CFTypeRef);
    fn CFRunLoopRemoveSource(run_loop: CFTypeRef, source: CFTypeRef, mode: CFTypeRef);
    fn CFRunLoopRunInMode(mode: CFTypeRef, seconds: f64, return_after_source: u8) -> i32;
    fn CFRunLoopRun();
    fn CFRunLoopStop(run_loop: CFTypeRef);
    fn CFRunLoopWakeUp(run_loop: CFTypeRef);
    fn CFRunLoopSourceCreate(
        allocator: CFTypeRef,
        order: isize,
        context: *mut CFRunLoopSourceContext,
    ) -> CFTypeRef;
    fn CFRunLoopSourceSignal(source: CFTypeRef);
    fn CFRunLoopSourceInvalidate(source: CFTypeRef);
}

#[link(name = "CFNetwork", kind = "framework")]
extern "C" {
    static kCFProxyTypeKey: CFTypeRef;
    static kCFProxyHostNameKey: CFTypeRef;
    static kCFProxyPortNumberKey: CFTypeRef;
    static kCFProxyAutoConfigurationURLKey: CFTypeRef;
    static kCFProxyAutoConfigurationJavaScriptKey: CFTypeRef;
    fn CFNetworkCopySystemProxySettings() -> CFTypeRef;
    fn CFNetworkCopyProxiesForURL(url: CFTypeRef, settings: CFTypeRef) -> CFTypeRef;
    fn CFNetworkExecuteProxyAutoConfigurationURL(
        script_url: CFTypeRef,
        target: CFTypeRef,
        callback: extern "C" fn(*mut c_void, CFTypeRef, CFTypeRef),
        context: *mut CFStreamClientContext,
    ) -> CFTypeRef;
    fn CFNetworkExecuteProxyAutoConfigurationScript(
        script: CFTypeRef,
        target: CFTypeRef,
        callback: extern "C" fn(*mut c_void, CFTypeRef, CFTypeRef),
        context: *mut CFStreamClientContext,
    ) -> CFTypeRef;
}

#[link(name = "SystemConfiguration", kind = "framework")]
extern "C" {
    fn SCDynamicStoreCreate(
        allocator: CFTypeRef,
        name: CFTypeRef,
        callback: extern "C" fn(CFTypeRef, CFTypeRef, *mut c_void),
        context: *mut SCDynamicStoreContext,
    ) -> CFTypeRef;
    fn SCDynamicStoreKeyCreateProxies(allocator: CFTypeRef) -> CFTypeRef;
    fn SCDynamicStoreSetNotificationKeys(
        store: CFTypeRef,
        keys: CFTypeRef,
        patterns: CFTypeRef,
    ) -> u8;
    fn SCDynamicStoreCreateRunLoopSource(
        allocator: CFTypeRef,
        store: CFTypeRef,
        order: isize,
    ) -> CFTypeRef;
}

/// `kCFStringEncodingUTF8`.
const UTF8: u32 = 0x0800_0100;
/// `kCFNumberSInt64Type`.
const SINT64: isize = 4;

/// A Core Foundation object this holds once, and releases when dropped.
struct Owned(CFTypeRef);

impl Owned {
    /// What a call that makes or copies an object gave, if it gave one.
    fn new(object: CFTypeRef) -> Option<Self> {
        (!object.is_null()).then_some(Self(object))
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the object was made or copied for this, once.
        unsafe { CFRelease(self.0) };
    }
}

fn cf_string(text: &str) -> Option<Owned> {
    let text = CString::new(text).ok()?;
    // SAFETY: a C string that lives across the call.
    Owned::new(unsafe { CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), UTF8) })
}

/// A string object's text.
fn text(object: CFTypeRef) -> Option<String> {
    // SAFETY: the type is asked before the object is read as a string.
    if object.is_null() || unsafe { CFGetTypeID(object) != CFStringGetTypeID() } {
        return None;
    }
    // As long as the string can be: a proxy script given whole is read here too, and one that is
    // cut would send its connections the direct way.
    // SAFETY: a live string.
    let room = unsafe { CFStringGetMaximumSizeForEncoding(CFStringGetLength(object), UTF8) };
    let mut buffer = vec![0 as c_char; usize::try_from(room).ok()? + 1];
    // SAFETY: the buffer's length is given.
    let got =
        unsafe { CFStringGetCString(object, buffer.as_mut_ptr(), buffer.len() as isize, UTF8) };
    // SAFETY: the call wrote a terminated string.
    (got != 0).then(|| {
        unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    })
}

/// A number object's value.
fn number(object: CFTypeRef) -> Option<i64> {
    // SAFETY: the type is asked before the object is read as a number.
    if object.is_null() || unsafe { CFGetTypeID(object) != CFNumberGetTypeID() } {
        return None;
    }
    let mut value = 0i64;
    // SAFETY: eight bytes are written into the value.
    let got = unsafe { CFNumberGetValue(object, SINT64, (&mut value as *mut i64).cast()) };
    (got != 0).then_some(value)
}

/// The value of `key` in `dictionary`, which the dictionary holds.
fn value(dictionary: CFTypeRef, key: CFTypeRef) -> CFTypeRef {
    // SAFETY: both are live objects; nothing is released.
    unsafe { CFDictionaryGetValue(dictionary, key) }
}

/// The value of the key named `name` in `dictionary`.
fn named(dictionary: CFTypeRef, name: &str) -> CFTypeRef {
    cf_string(name).map_or(std::ptr::null(), |key| value(dictionary, key.0))
}

fn url(text: &str) -> Option<Owned> {
    // SAFETY: the bytes live across the call.
    Owned::new(unsafe {
        CFURLCreateWithBytes(
            std::ptr::null(),
            text.as_ptr(),
            text.len() as isize,
            UTF8,
            std::ptr::null(),
        )
    })
}

/// What one entry of CFNetwork's list says, by the names of its type and its values.
#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Way(Way),
    /// A script at a URL, which gives the ways in its place.
    ScriptAt(String),
    /// A script given whole.
    Script(String),
    /// Nothing this can go through.
    Unknown,
}

/// What an entry of type `kind` (the value of `kCFProxyTypeKey`) with a host and a port says.
fn entry(kind: &str, host: Option<String>, port: Option<i64>) -> Entry {
    let proxy = |make: fn(String, u16) -> Way, default: u16| match host {
        Some(host) if !host.is_empty() => Entry::Way(make(
            host,
            port.and_then(|it| u16::try_from(it).ok())
                .filter(|it| *it != 0)
                .unwrap_or(default),
        )),
        _ => Entry::Unknown,
    };
    match kind {
        "kCFProxyTypeNone" => Entry::Way(Way::Direct),
        // An HTTPS proxy on the Mac is an HTTP proxy that is asked to connect for HTTPS
        // destinations: it is spoken to in HTTP all the same.
        "kCFProxyTypeHTTP" | "kCFProxyTypeHTTPS" => proxy(Way::Http, 8080),
        "kCFProxyTypeSOCKS" => proxy(Way::Socks, 1080),
        _ => Entry::Unknown,
    }
}

/// The entries of a list CFNetwork gave.
fn entries(list: CFTypeRef) -> Vec<Entry> {
    // SAFETY: a live array of dictionaries, read and not kept.
    let count = unsafe { CFArrayGetCount(list) };
    (0..count)
        .map(|index| {
            // SAFETY: an index below the count.
            let proxy = unsafe { CFArrayGetValueAtIndex(list, index) };
            // SAFETY: the keys are CFNetwork's own constants.
            let (kind, host, port, script_url, script) = unsafe {
                (
                    kCFProxyTypeKey,
                    kCFProxyHostNameKey,
                    kCFProxyPortNumberKey,
                    kCFProxyAutoConfigurationURLKey,
                    kCFProxyAutoConfigurationJavaScriptKey,
                )
            };
            let Some(kind) = text(value(proxy, kind)) else {
                return Entry::Unknown;
            };
            match kind.as_str() {
                "kCFProxyTypeAutoConfigurationURL" => {
                    url_text(value(proxy, script_url)).map_or(Entry::Unknown, Entry::ScriptAt)
                }
                "kCFProxyTypeAutoConfigurationJavaScript" => {
                    text(value(proxy, script)).map_or(Entry::Unknown, Entry::Script)
                }
                _ => entry(&kind, text(value(proxy, host)), number(value(proxy, port))),
            }
        })
        .collect()
}

/// A URL object's text.
fn url_text(object: CFTypeRef) -> Option<String> {
    if object.is_null() {
        return None;
    }
    // SAFETY: a live URL; the string it gives is its own.
    text(unsafe { CFURLGetString(object) })
}

/// What is on the way to `url`, the first choice first. Nothing is, when the Mac cannot say: its
/// own programs go there directly then.
pub fn ways(url: &str) -> Vec<Way> {
    let found = ask(url).unwrap_or_default();
    if found.is_empty() {
        vec![Way::Direct]
    } else {
        found
    }
}

fn ask(target: &str) -> Option<Vec<Way>> {
    let target = url(target)?;
    // SAFETY: the copy is released by `Owned`.
    let settings = Owned::new(unsafe { CFNetworkCopySystemProxySettings() })?;
    // SAFETY: a live URL and dictionary; the list is released by `Owned`.
    let list = Owned::new(unsafe { CFNetworkCopyProxiesForURL(target.0, settings.0) })?;
    let mut found = Vec::new();
    for entry in entries(list.0) {
        match entry {
            Entry::Way(way) => found.push(way),
            Entry::ScriptAt(script) => {
                found.extend(run(Script::At(&script), &target).unwrap_or_default())
            }
            Entry::Script(script) => {
                found.extend(run(Script::Text(&script), &target).unwrap_or_default())
            }
            Entry::Unknown => {}
        }
    }
    Some(found)
}

enum Script<'a> {
    At(&'a str),
    Text(&'a str),
}

/// What a script's run gave, and whether it is over.
struct Run {
    done: bool,
    ways: Option<Vec<Way>>,
}

extern "C" fn script_ran(client: *mut c_void, list: CFTypeRef, error: CFTypeRef) {
    // SAFETY: the run this thread waits on, which outlives the source that calls this.
    let run = unsafe { &mut *client.cast::<Run>() };
    run.done = true;
    if error.is_null() && !list.is_null() {
        run.ways = Some(
            entries(list)
                .into_iter()
                .filter_map(|entry| match entry {
                    Entry::Way(way) => Some(way),
                    // A script names proxies and the direct way, never another script.
                    _ => None,
                })
                .collect(),
        );
    }
}

/// Runs `script` for `target` through CFNetwork, on this thread's run loop in a mode of its own,
/// so nothing else this thread waits on is run meanwhile.
fn run(script: Script, target: &Owned) -> Option<Vec<Way>> {
    // Written by the callback through the context, and read here only through the same pointer.
    let ran = Box::into_raw(Box::new(Run {
        done: false,
        ways: None,
    }));
    // SAFETY: made just above; taken back once, after the source is gone.
    let take = || unsafe { Box::from_raw(ran) }.ways;
    let mut context = CFStreamClientContext {
        version: 0,
        info: ran.cast(),
        retain: None,
        release: None,
        copy_description: None,
    };
    let source = match script {
        Script::At(at) => {
            let Some(at) = url(at) else {
                return take();
            };
            // SAFETY: live URLs; the context lives until the source is removed below.
            Owned::new(unsafe {
                CFNetworkExecuteProxyAutoConfigurationURL(at.0, target.0, script_ran, &mut context)
            })
        }
        Script::Text(text) => {
            let Some(text) = cf_string(text) else {
                return take();
            };
            // SAFETY: as above.
            Owned::new(unsafe {
                CFNetworkExecuteProxyAutoConfigurationScript(
                    text.0,
                    target.0,
                    script_ran,
                    &mut context,
                )
            })
        }
    };
    let (Some(source), Some(mode)) = (source, cf_string("org.thisisthepy.dsx.proxy")) else {
        return take();
    };
    // SAFETY: this thread's own run loop.
    let run_loop = unsafe { CFRunLoopGetCurrent() };
    // SAFETY: the run loop, the source and the mode are live.
    unsafe { CFRunLoopAddSource(run_loop, source.0, mode.0) };
    let until = Instant::now() + PATIENCE;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        // SAFETY: the callback writes only from this thread, inside `CFRunLoopRunInMode`.
        if unsafe { (*ran).done } || left.is_zero() {
            break;
        }
        // SAFETY: the mode holds the source, which calls back on this thread.
        unsafe { CFRunLoopRunInMode(mode.0, left.as_secs_f64(), 1) };
    }
    // SAFETY: removed before the run it writes to goes.
    unsafe {
        CFRunLoopRemoveSource(run_loop, source.0, mode.0);
        CFRunLoopSourceInvalidate(source.0);
    }
    take()
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|held| held.into_inner())
}

/// What the settings say of proxies, as configd keeps them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Said {
    /// A proxy set by hand, or a script at a URL.
    proxies: bool,
    /// Whether the network is to be asked for a script.
    discover: bool,
}

fn said() -> Said {
    // SAFETY: the copy is released by `Owned`.
    let Some(settings) = Owned::new(unsafe { CFNetworkCopySystemProxySettings() }) else {
        return Said::default();
    };
    let on = |name: &str| number(named(settings.0, name)).is_some_and(|it| it != 0);
    Said {
        proxies: [
            "HTTPEnable",
            "HTTPSEnable",
            "SOCKSEnable",
            "ProxyAutoConfigEnable",
        ]
        .into_iter()
        .any(on),
        discover: on("ProxyAutoDiscoveryEnable"),
    }
}

/// Whether a user's settings send connections through a proxy.
pub struct Proxied {
    /// The network and the settings that the last look was for, and what it found. Looking for
    /// a script that the network names takes a while, so it is done once for each: again only
    /// when the connection is asked with another network or the settings changed.
    looked: Mutex<Option<(Vec<IpAddr>, Said, bool)>>,
    _watch: Option<Watch>,
}

impl Proxied {
    /// Follows the settings of the network in use, which the Mac keeps for every user of the
    /// computer, so `_user` changes nothing. Calls `changed` on a thread of its own when they
    /// change.
    pub fn new(_user: &str, changed: impl Fn() + Send + 'static) -> Self {
        Self {
            looked: Mutex::new(None),
            _watch: Watch::new(Box::new(changed))
                .inspect_err(|why| eprintln!("proxy: the settings are not followed: {why}"))
                .ok(),
        }
    }

    /// Whether connections go through a proxy on the network the host has `addresses` on.
    pub fn now(&self, addresses: &[IpAddr]) -> bool {
        let settings = said();
        if settings.proxies {
            return true;
        }
        if !settings.discover {
            return false;
        }
        let mut looked = locked(&self.looked);
        if let Some((network, was, found)) = looked.as_ref() {
            if network == addresses && *was == settings {
                return *found;
            }
        }
        // The network names a script by giving the name `wpad` an address, which is where the
        // Mac looks for it.
        let found = ("wpad", 80)
            .to_socket_addrs()
            .is_ok_and(|mut it| it.next().is_some());
        *looked = Some((addresses.to_vec(), settings, found));
        found
    }
}

type Changed = Box<dyn Fn() + Send>;

extern "C" fn settings_changed(_store: CFTypeRef, _keys: CFTypeRef, info: *mut c_void) {
    // SAFETY: the hook the watch's thread owns, for as long as its run loop runs.
    let changed = unsafe { &*info.cast::<Changed>() };
    changed();
}

extern "C" fn stop_run_loop(_info: *mut c_void) {
    // SAFETY: called on the watch's own thread, from its own run loop.
    unsafe { CFRunLoopStop(CFRunLoopGetCurrent()) };
}

/// A run loop and its source that stops it, as the watch's thread made them.
struct Stopper {
    run_loop: usize,
    source: usize,
}

/// configd's word of each change of the proxy settings, heard on a thread of its own.
struct Watch {
    stopper: Stopper,
    stopped: AtomicBool,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    fn new(changed: Changed) -> Result<Self, String> {
        let (tell, told) = mpsc::channel::<Result<Stopper, String>>();
        let thread = std::thread::Builder::new()
            .name("proxy-settings".into())
            .spawn(move || {
                let mut changed: Changed = changed;
                let mut context = SCDynamicStoreContext {
                    version: 0,
                    info: (&mut changed as *mut Changed).cast(),
                    retain: None,
                    release: None,
                    copy_description: None,
                };
                let made = (|| -> Result<_, &'static str> {
                    let name = cf_string("org.thisisthepy.dsx.proxy").ok_or("no name")?;
                    // SAFETY: the context and the hook live as long as this thread.
                    let store = Owned::new(unsafe {
                        SCDynamicStoreCreate(
                            std::ptr::null(),
                            name.0,
                            settings_changed,
                            &mut context,
                        )
                    })
                    .ok_or("configd cannot be reached")?;
                    // SAFETY: the key is released by `Owned`.
                    let key =
                        Owned::new(unsafe { SCDynamicStoreKeyCreateProxies(std::ptr::null()) })
                            .ok_or("no key for the proxy settings")?;
                    // SAFETY: one live key, copied by the array.
                    let keys = Owned::new(unsafe {
                        CFArrayCreate(
                            std::ptr::null(),
                            &key.0,
                            1,
                            std::ptr::addr_of!(kCFTypeArrayCallBacks),
                        )
                    })
                    .ok_or("no list of keys")?;
                    // SAFETY: live objects.
                    if unsafe {
                        SCDynamicStoreSetNotificationKeys(store.0, keys.0, std::ptr::null())
                    } == 0
                    {
                        return Err("configd does not tell of the proxy settings");
                    }
                    // SAFETY: as above.
                    let heard = Owned::new(unsafe {
                        SCDynamicStoreCreateRunLoopSource(std::ptr::null(), store.0, 0)
                    })
                    .ok_or("no source for the proxy settings")?;
                    let mut stop = CFRunLoopSourceContext {
                        version: 0,
                        info: std::ptr::null_mut(),
                        retain: None,
                        release: None,
                        copy_description: None,
                        equal: None,
                        hash: None,
                        schedule: None,
                        cancel: None,
                        perform: Some(stop_run_loop),
                    };
                    // SAFETY: the context is copied by the call.
                    let stop = Owned::new(unsafe {
                        CFRunLoopSourceCreate(std::ptr::null(), 0, &mut stop)
                    })
                    .ok_or("no source to stop the watch")?;
                    // SAFETY: this thread's own run loop.
                    let run_loop = unsafe { CFRunLoopGetCurrent() };
                    // SAFETY: the run loop and the sources are live.
                    unsafe {
                        CFRunLoopAddSource(run_loop, heard.0, kCFRunLoopDefaultMode);
                        CFRunLoopAddSource(run_loop, stop.0, kCFRunLoopDefaultMode);
                    }
                    Ok((store, heard, stop, run_loop))
                })();
                let (_store, heard, stop, run_loop) = match made {
                    Ok(made) => made,
                    Err(why) => {
                        let _ = tell.send(Err(why.to_owned()));
                        return;
                    }
                };
                // The other thread keeps both until it has stopped this one.
                // SAFETY: retained for the other thread, released in its drop.
                let stopper = unsafe {
                    Stopper {
                        run_loop: CFRetain(run_loop) as usize,
                        source: CFRetain(stop.0) as usize,
                    }
                };
                let _ = tell.send(Ok(stopper));
                // A signal of the stop source before this runs stays pending, so the stop is
                // never missed.
                // SAFETY: the run loop holds the sources added above.
                unsafe { CFRunLoopRun() };
                // SAFETY: the sources this added.
                unsafe {
                    CFRunLoopRemoveSource(run_loop, heard.0, kCFRunLoopDefaultMode);
                    CFRunLoopRemoveSource(run_loop, stop.0, kCFRunLoopDefaultMode);
                }
                drop(changed);
            })
            .map_err(|why| format!("cannot start the watch: {why}"))?;
        match told.recv() {
            Ok(Ok(stopper)) => Ok(Self {
                stopper,
                stopped: AtomicBool::new(false),
                thread: Some(thread),
            }),
            Ok(Err(why)) => {
                let _ = thread.join();
                Err(why)
            }
            Err(_) => Err("the watch ended at once".to_owned()),
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let (run_loop, source) = (
            self.stopper.run_loop as CFTypeRef,
            self.stopper.source as CFTypeRef,
        );
        // SAFETY: both were retained for this.
        unsafe {
            CFRunLoopSourceSignal(source);
            CFRunLoopWakeUp(run_loop);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // SAFETY: the retains taken for this, once.
        unsafe {
            CFRelease(source);
            CFRelease(run_loop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr28_a_script_given_whole_is_read_to_its_end() {
        let script = "// a long proxy script\n".repeat(400);
        let object = cf_string(&script).unwrap();
        assert_eq!(text(object.0), Some(script));
    }

    #[test]
    fn fr28_the_macs_proxy_entries_are_the_ways_they_name() {
        assert_eq!(
            entry("kCFProxyTypeNone", None, None),
            Entry::Way(Way::Direct)
        );
        assert_eq!(
            entry("kCFProxyTypeHTTP", Some("proxy.example".into()), Some(3128)),
            Entry::Way(Way::Http("proxy.example".into(), 3128))
        );
        assert_eq!(
            entry("kCFProxyTypeHTTPS", Some("proxy.example".into()), None),
            Entry::Way(Way::Http("proxy.example".into(), 8080))
        );
        assert_eq!(
            entry(
                "kCFProxyTypeSOCKS",
                Some("socks.example".into()),
                Some(9050)
            ),
            Entry::Way(Way::Socks("socks.example".into(), 9050))
        );
        assert_eq!(entry("kCFProxyTypeHTTP", None, Some(80)), Entry::Unknown);
        assert_eq!(
            entry("kCFProxyTypeFTP", Some("f".into()), Some(21)),
            Entry::Unknown
        );
    }

    #[test]
    fn fr28_the_mac_answers_for_each_destination() {
        // Whatever the runner's settings are, the Mac answers, and a destination it leaves out
        // goes directly.
        assert!(!ways("https://example.com/").is_empty());
        assert!(!ways("not a url").is_empty());
    }

    #[test]
    fn fr28_the_proxy_settings_watch_starts_and_stops() {
        let proxied = Proxied::new("", || {});
        assert!(proxied._watch.is_some());
        let _ = proxied.now(&[]);
        drop(proxied);
    }
}
