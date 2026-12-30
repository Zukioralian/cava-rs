use super::*;

// Only the public ABI prefixes read by the callback are needed. The stream
// runs on the main loop, never on PipeWire's real-time processing thread.
#[repr(C)]
struct Chunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}
#[repr(C)]
struct Plane {
    kind: u32,
    flags: u32,
    fd: i64,
    map_offset: u32,
    capacity: u32,
    data: *const u8,
    chunk: *const Chunk,
}
#[repr(C)]
struct Buffer {
    n_meta: u32,
    n_data: u32,
    meta: Handle,
    planes: *const Plane,
}
#[repr(C)]
struct Events {
    version: u32,
    destroy: Handle,
    state: unsafe extern "C" fn(Handle, i32, i32, Str),
    // control_info, io_changed, param_changed, add_buffer, remove_buffer
    unused: [Handle; 5],
    process: unsafe extern "C" fn(Handle),
    drained: Handle,
}
api!(PipeWire, c"libpipewire-0.3.so.0", {
    pw_init: unsafe extern "C" fn(*mut i32, *mut *mut *mut c_char),
    pw_main_loop_new: unsafe extern "C" fn(Handle) -> Handle,
    pw_main_loop_get_loop: unsafe extern "C" fn(Handle) -> Handle,
    pw_main_loop_run: unsafe extern "C" fn(Handle) -> i32,
    pw_main_loop_quit: unsafe extern "C" fn(Handle) -> i32,
    pw_main_loop_destroy: unsafe extern "C" fn(Handle),
    pw_properties_new: unsafe extern "C" fn(Str, ...) -> Handle,
    pw_properties_set: unsafe extern "C" fn(Handle, Str, Str) -> i32,
    pw_stream_new_simple: unsafe extern "C" fn(Handle, Str, Handle, *const Events, Handle) -> Handle,
    pw_stream_connect: unsafe extern "C" fn(Handle, i32, u32, u32, *const *const Format, u32) -> i32,
    pw_stream_destroy: unsafe extern "C" fn(Handle),
    pw_stream_dequeue_buffer: unsafe extern "C" fn(Handle) -> *mut *const Buffer,
    pw_stream_queue_buffer: unsafe extern "C" fn(Handle, *mut *const Buffer) -> i32,
});

// SPA EnumFormat object. Each scalar property is key, flags, pod size/type,
// value and padding to an 8-byte boundary. Last property is an Id array.
#[repr(C, align(8))]
struct Format {
    object: [u32; 4],
    props: [[u32; 6]; 5],
    positions: [u32; 8],
}
const ID: u32 = 3;
const INT: u32 = 4;
const S16: u32 = if cfg!(target_endian = "little") {
    0x103
} else {
    0x104
};
static FORMAT: Format = Format {
    object: [size_of::<Format>() as u32 - 8, 15, 0x40003, 3],
    props: [
        [1, 0, 4, ID, 1, 0], // audio
        [2, 0, 4, ID, 1, 0], // raw
        [0x10001, 0, 4, ID, S16, 0],
        [0x10003, 0, 4, INT, RATE as u32, 0],
        [0x10004, 0, 4, INT, 2, 0],
    ],
    positions: [0x10005, 0, 16, 13, 4, ID, 3, 4], // FL, FR
};

struct Session<'a> {
    api: &'a PipeWire,
    main: Handle,
    stream: Handle,
    sink: &'a Capture,
    // The stream linked to a node (paused or streaming), and whether it
    // ended in an error state rather than a clean stop.
    ready: bool,
    error: bool,
}

unsafe extern "C" fn state(user: Handle, old: i32, new: i32, _: Str) {
    unsafe {
        let s = &mut *user.cast::<Session>();
        // pw_stream_state: -1 error, 0 unconnected, 1 connecting,
        // 2 paused, 3 streaming. Paused means linked but idle, which
        // is normal for a passive sink monitor.
        if new >= 2 {
            s.ready = true;
            s.sink.set_pw_ready();
        }
        if new < 0 || (old > 0 && new == 0) {
            s.error = true;
            (s.api.pw_main_loop_quit)(s.main);
        }
    }
}

unsafe extern "C" fn process(user: Handle) {
    unsafe {
        let s = &*user.cast::<Session>();
        let handle = (s.api.pw_stream_dequeue_buffer)(s.stream);
        if handle.is_null() {
            return;
        }
        // The mapped interleaved samples are borrowed until queue_buffer.
        if let Some(buffer) = (*handle).as_ref()
            && buffer.n_data > 0
            && let Some(plane) = buffer.planes.as_ref()
            && let Some(chunk) = plane.chunk.as_ref()
            && chunk.flags & 3 == 0
            && plane.capacity > 0
            && !plane.data.is_null()
        {
            let start = chunk.offset % plane.capacity;
            let len = chunk.size.min(plane.capacity - start) as usize / size_of::<Frame>();
            let data = plane.data.add(start as usize).cast::<Frame>();
            if data.is_aligned() {
                s.sink.push(std::slice::from_raw_parts(data, len));
            }
        }
        (s.api.pw_stream_queue_buffer)(s.stream, handle);
    }
}

impl PipeWire {
    pub(super) fn init(&self) {
        unsafe { (self.pw_init)(ptr::null_mut(), ptr::null_mut()) };
    }
    pub(super) fn record(&self, source: &CStr, sink: &Capture) -> BackendResult {
        let name = source.to_bytes();
        let monitor = name.strip_suffix(b".monitor");
        let target = CString::new(monitor.unwrap_or(name)).unwrap_or_default();
        let null = ptr::null_mut();
        let events = Events {
            version: 0,
            destroy: null,
            state,
            unused: [null; 5],
            process,
            drained: null,
        };
        sink.reset_pw();
        // The session and event table remain alive until the stream is destroyed.
        unsafe {
            let main = (self.pw_main_loop_new)(null);
            if main.is_null() {
                return Err((false, "cannot create the PipeWire main loop".into()));
            }
            let mut session = Session {
                api: self,
                main,
                stream: null,
                sink,
                ready: false,
                error: false,
            };
            let props = (self.pw_properties_new)(
                c"media.type".as_ptr(),
                c"Audio".as_ptr(),
                c"media.category".as_ptr(),
                c"Capture".as_ptr(),
                c"node.latency".as_ptr(),
                c"512/48000".as_ptr(),
                ptr::null::<c_char>(),
            );
            let mut result = Err((
                false,
                format!(
                    "cannot capture from '{}': stream setup failed",
                    source.to_string_lossy()
                ),
            ));
            if !props.is_null() {
                if monitor.is_some() || name == b"auto" {
                    (self.pw_properties_set)(
                        props,
                        c"stream.capture.sink".as_ptr(),
                        c"true".as_ptr(),
                    );
                    // A monitor must not keep an otherwise unused sink awake.
                    (self.pw_properties_set)(props, c"node.passive".as_ptr(), c"true".as_ptr());
                }
                if !matches!(target.as_bytes(), b"auto" | b"auto_input") {
                    (self.pw_properties_set)(props, c"target.object".as_ptr(), target.as_ptr());
                }
                let stream = (self.pw_stream_new_simple)(
                    (self.pw_main_loop_get_loop)(main),
                    c"omni-cava".as_ptr(),
                    props,
                    &events,
                    (&raw mut session).cast(),
                );
                if !stream.is_null() {
                    session.stream = stream;
                    // Input, any node, AUTOCONNECT | MAP_BUFFERS.
                    let connected = (self.pw_stream_connect)(
                        session.stream,
                        0,
                        u32::MAX,
                        1 | 4,
                        &(&raw const FORMAT),
                        1,
                    );
                    if connected < 0 {
                        result = Err((
                            false,
                            format!(
                                "cannot capture from '{}': pw_stream_connect failed ({connected})",
                                source.to_string_lossy()
                            ),
                        ));
                    } else {
                        sink.register_pw(main, self.pw_main_loop_quit as usize);
                        if !sink.stopped() {
                            (self.pw_main_loop_run)(main);
                        }
                        sink.unregister_pw();
                        result = if sink.pw_timed_out() {
                            Err((
                                session.ready,
                                format!(
                                    "no capture stream from '{}' within 3 seconds; check the device name and that PipeWire is running",
                                    source.to_string_lossy()
                                ),
                            ))
                        } else if session.error && !sink.stopped() {
                            Err((
                                session.ready,
                                format!(
                                    "capture stream from '{}' failed; check the device name and that PipeWire is running",
                                    source.to_string_lossy()
                                ),
                            ))
                        } else {
                            Ok(session.ready)
                        };
                    }
                    (self.pw_stream_destroy)(stream);
                }
            }
            (self.pw_main_loop_destroy)(main);
            result
        }
    }
}
