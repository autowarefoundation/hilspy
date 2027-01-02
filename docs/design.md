# Design

## Layers

```
Python API     python/hilspy/                 open, Channel (sync + asyncio), merge, Message, Periodic, Error, register_*
PyO3 layer     crates/hilspy-python           conversions, GIL release, Python plugins as Rust traits
Rust core      crates/hilspy-core             Channel = Transport + Codec; registries; formats
State charts   crates/hilspy-chart            the chart and system files, their checks, chart -> C (no I/O)
Studio         python/hilspy/studio + studio/ python -m hilspy.studio: a local server + a WebAssembly page
               web/                           the same page without a server (GitHub Pages): the core in the browser
Crates         socketcan, can-dbc, afibex,    I/O and parsing
               libsbf, ...
```

The core has no Python dependency, so a Rust-side scenario runner or a
real-time process can use it directly.

## Channel = Transport + Codec

```
           send(Message)                               recv() -> Message
               |                                              ^
         name? |-- no --> its Packet                          | (pending queue)
               |                                              |
           Codec::encode -> [Packet]                  Codec::decode(Packet) -> [Message]
               |                                              ^
           Transport::send(Packet)                    Transport::recv(timeout) -> Packet
```

* **Packet**: bytes, at most one bus header and a reception timestamp. It is
  what a transport moves: a CAN, LIN or FlexRay frame, a UDP datagram, a TCP
  chunk, a file chunk. Headers: CAN (`id`, `extended`, `fd`, `brs`), LIN
  (`id` 0..=63, the checksum model and the checksum byte; the protected
  identifier is derived) and FlexRay (`slot`, `cycle`, `channel` A/B/AB).
  A LIN packet's bytes are the data bytes, the checksum travels in the
  header, so a simulated bus can carry a bad one. `Packet::check_headers`
  enforces the ranges; `mem://` checks and carries every header, and Python
  sees them as `Message` attributes (`bus`, `id`, `extended`, `fd`,
  `enhanced`, `checksum`, `cycle`, `channel`).
* **Message**: an optional name, named fields (`Value`: null, bool, int,
  float, str, map) and the packet it came from or goes out as. A nameless
  message bypasses the codec in both directions.
* **Transport** (`send`, `recv(timeout)`, `close`; `&self`, `Send + Sync`): one
  transport serves a receiving thread and periodic senders at once.
* **Codec** (`encode(&mut, &Message)`, `decode(&mut, Packet)`; `Send`): may keep
  state across packets (the SBF decoder reassembles blocks across TCP chunks).
  The channel holds it behind a mutex. `cycle_time(&Message)` (default
  `None`) answers from a network description: `dbc` and `fibex` give the
  message's `dbc::Message::cycle_time`, which is `GenMsgCycleTime` or the
  frame triggering's `CYCLIC-TIMING` (`xs:duration`, read with `roxmltree`
  as afibex skips timings). `Channel::every(None, ..)` takes it as the
  period and fails with a `Config` error naming the message without one.
* **Periodic**: one thread per cyclic message with absolute deadlines (no
  drift; a deadline missed by more than a period is skipped). The message is
  encoded on every tick, so time-stamping codecs (`sbf` fills `tow`/`wnc`)
  stamp each send; it is encoded once up front so a bad message fails at
  `every()`, not silently on the thread.

## Asynchronous reception and several buses

`Channel::subscribe(deliver)` receives on a dedicated thread and hands every
message (or receive error, then one `Closed`) to `deliver` as it arrives.
The Python layer builds on it: `arecv` / `async for` deliver into an
`asyncio.Queue` through `loop.call_soon_threadsafe`, and `merge(*channels)`
subscribes every channel into one queue (asyncio or thread-safe), tagged with
its channel. Awaiting therefore never blocks the event loop and buses are
received concurrently. A subscription is its channel's only consumer
(`recv` refuses meanwhile); dropping it (or the `merge`) stops its thread.
Sends from asyncio (`asend`) run in a worker thread because a transport may
block (a full CAN queue, TCP back-pressure).

## Virtual clock

`Clock` (`src/clock.rs`) is a priority queue of work keyed by `(due ns,
sequence)`. `advance_to(t)` pops what is due up to `t` in order, moving `now`
to each due time before running it, so work can schedule more work within
the same step; a lock keeps steps from several threads apart. A channel opened
on a clock:

* schedules `every()` as self-rescheduling ticks (first at once) instead of
  a thread; stop, update and period changes apply at the next tick;
* sends a paced message's first packet at once and schedules the rest at
  their timestamp offsets (whole microseconds), so a revolution is spread
  over the steps that cover it; a failed deferred send is reported by the
  next send;
* stamps messages to encode with the clock's time (codecs use
  `Message::timestamp` for the times they write) and received packets with
  the time of reception.

## Link outages

`Channel::disconnect(direction, duration, messages)` (`src/outage.rs`)
simulates a lost link above the transport, for fault injection. Each side
(send, receive) holds an optional cut: what it stops (everything, or messages
by name) and its end (never, until `reconnect`; a wall-clock instant; or a
virtual time), ended lazily when next looked at. An atomic flag keeps the
per-packet check lock-free while nothing is cut. A send encodes as usual (codec
state moves on) and `Inner::send_packet`, which deferred paced packets and
periodic ticks go through as well, drops the packets of a stopped message. A
receive drops the packets read while the receive side is down, or decodes them
and drops the stopped messages, keeping the rest. Whatever the transport
buffered meanwhile is drained when the receive side comes back (at
`reconnect`, or at the next receive after a timed cut ends), whatever the
transport stamped it, so nothing queued during the outage surfaces after it.
The transport is not touched: a TCP connection stays up and goes quiet.

## Pluggability

`transport::register(scheme, factory)` and `codec::register(name, factory)`
hold `Arc<dyn Fn(...)>` factories in process-wide registries that the built-in
ones also live in; `Channel::open(url, codec, options)` looks both up.
Options are typed `Value`s; URL query values are strings that readers parse
(`?fd`, `?fd=1`, `?fd=true`), and `Options::finish` rejects any option a
transport or codec did not consume, so a typo fails loudly.

The Python layer registers Python objects through the same registries:
`PyTransport` and `PyCodec` implement the Rust traits by calling the object's
methods with the GIL attached. Every core call that can reach a codec or
transport (open, send, recv, every, update) runs with the GIL released, so a
Rust thread (a periodic sender) can call into a Python plugin without
deadlocking. A Python exception raised in a plugin travels through the core as
`Error::External` and is re-raised unchanged.

## Transports

* `can://`: raw `CanSocket` or, with `?fd`, `CanFdSocket`; kernel filters
  (`?filter=ID:MASK`, the identifier kind matched through `CAN_EFF_FLAG`);
  receive polls in 100 ms slices so `close()` wakes a blocked receiver. Remote
  and error frames are not delivered.
* `mem://`: a registry of hubs by name; each endpoint has a bounded queue
  (oldest dropped) and software filters (CAN). Packets keep their headers,
  so LIN and FlexRay frames travel with their metadata.
* `udp://`: one datagram per packet; a listener replies to the last sender.
* `tcp://`: reader threads push chunks into a queue; a server broadcasts sends
  to every connected client and drops broken ones. A client channel ends when
  the connection does.
* `file://` CAN logs (`transport/can_log.rs`): BLF and ASC through
  `blf_asc`, candump through `socketcan::dump` (Linux, like `can://`); each
  data frame is a packet with its CAN header and recorded time; `?realtime`
  spaces replayed frames as recorded. Raw files stay byte streams.
* `serial://`: the `serialport` crate (built without libudev, so wheels need
  no system library); a reader and a cloned writer handle, reads in 100 ms
  slices so close is noticed; packets are stream chunks like TCP's.
* `v4l2://` (`transport/v4l2/`, Linux): one packet per frame, no system
  library. `frame.rs` converts a raw frame (tightly packed, or in
  GStreamer's padded layout) or a JPEG / PNG (the `image` crate, scaled
  with a triangle filter) through RGB8 into the output format (YUV BT.601,
  video range). `device.rs` sets the format with `VIDIOC_S_FMT` and queues
  every frame through two memory-mapped buffers (`REQBUFS`, `QBUF`/`DQBUF`,
  `STREAMON` once, `STREAMOFF` on close), as `v4l2sink` does: v4l2loopback
  0.12 makes no output of a device again once a `write()` writer closed it.
  Opening writes a black frame, so a client started first finds a camera.
  A device that refuses the format fails at `open`; a frame of the wrong
  size or an image that does not decode fails its own send only. It
  receives nothing. `tools/setup_host.py` (ansible-runner,
  `hilspy/ansible/v4l2loopback.yml`) prepares an amd64 or arm64 host: the
  running kernel's own v4l2loopback module, or without one its headers
  (`/lib/modules/<release>/build`, else the first of
  `linux-headers-<release>`, `nvidia-l4t-kernel-headers` (Jetson),
  `raspberrypi-kernel-headers` that apt knows) before DKMS, packages, the
  persistent v4l2loopback configuration (reloaded only when the loaded
  devices' labels differ) and the `video` group.
* `file://`: replay in 64 KiB chunks (ends at EOF, or `?follow`), or record
  packet bytes (`?write`, `?append`).
* `ecu://`: virtual ECUs, see [below](#virtual-ecus).

## Codecs

* `dbc`: `can-dbc` parses; `Database::from_dbc` resolves value tables,
  comments, `GenMsgCycleTime`, `GenSigStartValue`, `VFrameFormat`,
  `SIG_VALTYPE_` floats and multiplexing (`M`/`mN` and `SG_MUL_VAL_` ranges).
  Signals assigned to no message, which Vector tools write under
  `VECTOR__INDEPENDENT_SIG_MSG`, are left out.
  Bit layout: Intel signals occupy `start..start+size`; Motorola signals are
  `size` bits from the start bit's position in most-significant-first order.
  Integer raw values are unsigned or two's complement (the DBC value types),
  or sign-magnitude / one's complement (`ValueKind`, for FIBEX codings).
  The tests cross-check payloads against `cantools`.
* `dbc` + `e2e`: `codec/e2e.rs` maps a per-message configuration (a
  mapping option) onto an `autosar-e2e` profile; a sender instance protects
  the packed payload (counter and CRC), a receiver instance checks it and
  the result becomes the `e2e` field. `every()` sends its first message
  itself instead of dry-run encoding it, so stateful codecs (E2E counters,
  sequence numbers) never lose a value.
* `dbc` + `ecu`: `dbc::Message` keeps its `transmitters` (`BO_` and
  `BO_TX_BU_`) and `receivers` (its signals' receivers), and
  `Database::ecus` lists the nodes plus any ECU they name. With the option,
  `encode` refuses a message the ECU does not transmit and `decode` returns
  a frame it does not receive as a nameless message, before any E2E check.
  No transmitter field is added to decoded messages: it would change every
  decoded field set and what a decoded message re-encodes (strict mode).
* `fibex`: `afibex` parses channels, frames, PDUs, signals and coded types;
  `roxmltree` reads, by element ID, what it leaves out (frame triggerings
  with identifier, extended addressing, CAN FD and cyclic timing; ECU
  connectors, whose input and output ports' `FRAME-TRIGGERING-REF`s become
  each message's receivers and transmitters; compu methods with
  scale limits, rational coefficients and texttable names, physical
  constraints and units). `fibex::load` turns one channel into a `dbc`
  `Database` (each signal's PDU bits mapped through its PDU instance to
  frame bits, low-high as an offset, high-low as the value bits of a
  Motorola field of the PDU's length, which `dbc::bits::layout` turns back into a start bit and byte
  order; clashing names qualified as `PDU.Signal`; a multiplexed PDU's switch
  becomes the multiplexor and its switched PDUs' signals are multiplexed on
  their switch codes, in the multiplexed PDU's bit numbering), and the codec is the `dbc` codec over it, so
  the bit layout, options and E2E are shared. `fibex::load_channel` adds the
  channel's bus, from its cluster's `PROTOCOL`: on a LIN channel the
  identifiers are LIN frame identifiers, each frame has a checksum model
  (triggering `CHECKSUM-TYPE`, else the cluster's protocol version; 0x3C/0x3D
  classic) and the `SCHEDULE-TABLE`s (read with `roxmltree`: entries with a
  `DELAY` and optionally a `FRAME-TRIGGERING-REF`) set each message's cycle
  time to the table period over the frame's entry count (the `schedule`
  option's table, else the first that sends the frame). The LIN codec wraps
  the `dbc` codec (`Dbc::payload` / `Dbc::decode_as`, which the CAN framing
  uses too) with LIN framing: the header gets the identifier, model and
  checksum; decoding verifies the checksum under the frame's model after the
  `ecu` filter and before E2E, and a mismatch is `Error::Decode` (a
  link-layer check like the CAN CRC: no message, the stream continues),
  unlike E2E's status field. On a FlexRay channel the triggerings'
  `ABSOLUTELY-SCHEDULED-TIMING`s (slot, base cycle, repetition) place the
  frames; frames share slots across cycles, so the database is built
  `without_identifiers`. Decoding matches channel (A/B/AB overlap), slot and
  `cycle % repetition == base`; encoding picks the first matching cycle
  counter at or after the message time's cycle (`floor(t / cycle) % 64`),
  so frames sent on a virtual clock land in their own cycles. Cycle times
  are the cluster `CYCLE` (or macroticks) times the repetition. No hardware
  transport exists for either bus; `mem://` carries both. Compu methods that one factor
  and offset plus exact value table entries cannot express become a
  per-signal `dbc::Coding` (texttable ranges, piecewise linear and rational
  scales; `dbc/coding.rs`) that `Signal` encoding and decoding consult
  instead; DBC signals have none, so their fast path is unchanged. Rational
  scales encode exactly when linear, else by bisection over a scale on which
  the function is strictly monotonic (checked at every integer raw value up
  to 2^16 of them, else at 2^16 evenly spaced points). `tests/data/network.dbc`
  describes the fixture's Body channel; the tests require identical models
  and payloads.
* `someip:FILE`: `afibex` parses the FIBEX 4 services (methods, events,
  fields with getter/setter/notifier, datatypes, codings, utilizations).
  `asomeip` only renders a payload as display text, so the PRS_SOMEIP
  serializer (`codec/someip/payload.rs`) is ours, both ways, over afibex's
  model: whole-byte integers in either byte order, floats, enums, UTF-8 /
  UTF-16 / Latin-1 strings with leading length or fixed size, fixed and
  dynamic (multi-dimensional) arrays, structures with optional length fields,
  unions and typedefs. The tests decode every encoded payload with `asomeip`
  and require the same values. Messages are `Service.Method`; the header
  becomes fields and is filled on encode (session IDs count per method).
  Framing is by the length field with a buffer per packet source, which
  covers several messages per UDP datagram and TCP streams alike; a payload
  that fails stashes the messages decoded before it for the next call.
  SOME/IP-TP and SOME/IP-SD are not interpreted (nameless messages).
* `sbf`: own framing (`$@`, length a multiple of 4, CRC-16/XMODEM, resync one
  byte after a bad CRC) so every block keeps its raw bytes; bodies go to
  `libsbf::parse_datagram` and `sbf/fields.rs` maps common navigation blocks to
  fields. Encoders follow the SBF reference layouts (PVTGeodetic rev 2,
  PosCovGeodetic rev 0, AttEuler rev 1); the `epoch` option rounds defaulted
  TOWs down to the epoch so blocks sent apart carry their epoch's time.
* `nmea`, `ubx`, `rtcm`: stream framing per packet source (sentences to
  `\n`; UBX sync, length and Fletcher checksum; RTCM through
  `rtcm_rs::next_msg_frame`), then the `nmea`, `ublox` and `rtcm-rs` crates
  parse; their serde representation becomes the fields (`value::from_json`:
  numeric arrays become typed arrays, other arrays `Value::List`). RTCM
  encodes through the crate as well (`to_json` -> serde -> `MessageBuilder`);
  the crates do not write NMEA sentences or NAV-PVT, so those encoders are
  ours, cross-checked against pynmeagps and pyubx2 in the tests.
* `lidar:MODEL`: data-driven. A sensor is a **profile**
  (`crates/hilspy-core/lidar/lidar_profile.proto`): the packet layout
  (size, constant/verified bytes, blocks of `azimuth + units`, unit layout,
  banks per firing, firings per block, distance unit, offsets of the return
  mode, motor speed, timestamp and sequence), per-channel elevation /
  azimuth offset / firing offset, return modes, firing timing and range.
  Profiles are authored as protobuf text (`lidar/profiles/*.txtpb`, channel
  angles from tier4/nebula), compiled to the committed binary
  `lidar/profiles.binpb` (`cargo run -p hilspy-core --example
  lidar_profiles`; `tests/lidar_profiles.rs` fails when it is stale) and
  embedded with `include_bytes!`. `build.rs` generates the prost types with
  protox, so no `protoc` is needed. One generic engine (`src/lidar/`) reads
  every layout: Hesai Pandar40P/64/QT64/QT128/XT16/XT32/XT32M/128E3X/128E4X/
  AT128 and Velodyne VLP-16 (+Hi-Res)/VLP-32C/VLP-32MR/HDL-32E/HDL-64E/
  VLS-128. A new sensor is a new profile (`profiles=FILE` adds a
  `ProfileSet` at run time), not new code.
  Sensors that scan without rotating have formats no block layout
  expresses, so a profile holds one of three layouts (`oneof format`):
  blocks (`Layout`), Seyond InnoDataPackets (`SeyondLayout`: INNO / EN /
  COMPACT blocks, the SDK's CRC-32C, angle tables and position-correction
  tables as data; `src/lidar/seyond.rs`) or Cepton STDV points
  (`CeptonLayout`; `src/lidar/cepton.rs`). `Decoded::frame` tells the codec
  where scans begin: the azimuth phase, a Seyond frame index, or Cepton
  frame-parity runs. Falcon-K1/K2, Robin-W, Robin-E1X, Hummingbird-D1 and
  Cepton Nova/Nova Ultra/Vista-X90/X90 Plus/X120 Plus/Ultra are profiles of
  these. Both were cross-checked against the vendors' SDKs (Seyond
  `get_pcd` on hilspy's packets, and hilspy on random SDK-built packets;
  Cepton SDK2/SDK3 over UDP).
  A Robin-E1X or Hummingbird-D1 unit's angle table is factory calibration,
  so it is data too: `AngleTable.table` embeds the packet the sensor serves
  (`examples/seyond_profile.rs`), kept byte for byte. The SDK asks a live
  sensor for it, its ports and versions over HTTP before reading packets;
  the codec option `http` starts `src/lidar/command.rs`, a std-only server
  of those `/command/` requests (one thread, one request per connection,
  no `X-INNO-CRC32`, which the SDK checks only when present), for the life
  of the codec.
  Decoding yields per-point columns (`Value::Array`, `array.array` in
  Python) and cuts scans where the azimuth passes `phase` (or one message per
  packet). Encoding grids a point cloud into the firing columns of one
  revolution (nearest point per channel and column, whole packets per
  revolution) for simulating a sensor in the loop; `Codec::paced` makes the
  channel send them spaced by their timestamps, as the sensor streams them. Angles are nominal:
  per-unit calibration (distance corrections, AT128 mirror tables) is not
  modelled.

## Virtual ECUs

`ecu://system.json` (`src/ecu/`) runs the ECUs of a system file; the `json`
codec carries what they do and takes their inputs, so it needs no public API
of its own.

* **An ECU is an FMU** (co-simulation, FMI 2.0 or 3.0, through `fmi-rs`).
  FMI is what automotive tools exchange, and it covers the variables, the
  time and the log, but it does not describe state machines. So the logic is
  drawn as a chart of our own (`hilspy-chart`) and *built into* an FMI 3.0
  FMU: C source generated from the chart, compiled by the host's compiler
  (`build.rs`), or by the `ziglang` package's (the extra `hilspy[ecu]`) on a
  host without one: `hilspy-python` tells the core where it is. It is a
  compiler in a wheel for Linux, macOS and Windows; an embedded one (TinyCC)
  has no usable macOS output and is LGPL. Charts and FMUs of other tools then run the same way, and
  the FMU of a chart runs in other tools. It carries its chart
  (`extra/io.github.autowarefoundation.hilspy/chart.json`), which the studio
  shows.
* **Step** (`engine.rs`): the ECUs due at a time first take what their buses
  delivered, then all compute, then send. What one sends is seen by the
  others at their next step whatever their order, so a run on a virtual clock
  is repeatable. On the wall clock one thread does the same; lag is reported
  (`ecu.overrun`). An ECU whose FMU fails stops, the others go on.
* **Clock**: `Transport::start(clock)` (a default no-op) gives a transport
  the channel's clock before its first use.
* **Charts** (`hilspy-chart`): states and transitions are ours, the code in
  them is C, not a language of our own. Each guard or action becomes the body
  of a C function (`code.rs`) with the chart's variables as local variables,
  written back at its end: so `const` protects inputs, a guard changes
  nothing, and names need no translation. `after()`, `active()`, `held()` ...
  are macros. `Chart::check()` lists what is wrong with the chart itself;
  the C compiler checks the code. `#line` makes it name the state or
  transition and the field, and `diagnostics()` reads its messages (GCC,
  Clang, MSVC); of its warnings, those about the chart's code count. The
  studio's page asks the server for that (`/api/check`).
  `held()` and `rising()` keep a record for each place they are written at
  (`__COUNTER__`); guards that use them are evaluated at the start of every
  run (`chart_watch`), as a guard is not reached in every run.
  Order in one step, from the outermost
  active state inwards: the first transition of a state whose guard holds is
  taken, and nothing inside runs; a state that stays runs its `during`, then
  the states inside it.
* **Log**: a transition calls FMI's `logMessage` in the category `logEvents`
  with `t=1.230000 transition 3: Standby -> Active [guard]` (`parse_event`
  reads it back); `3` is the place in the chart, so a viewer can point at it.
  `log` of an ECU selects the categories; `fmi-rs` has no
  `fmi2SetDebugLogging`, so those of an FMI 2.0 FMU are filtered here.
* **Fuzzing** (`explore/`, `python -m hilspy.fuzz`): LibAFL looks for inputs;
  the corpus, the scheduling, the feedback and most mutations are its own.
  Ours are the meaning of its bytes (changes of an input and the time until
  the next; often a number written in the chart's code, as limits are), one
  mutation that puts whole changes in, and what counts as new: transitions,
  pairs of them, active states, the size of the variables, and the branches of
  the C code. For these the FMU is compiled with
  `-fsanitize-coverage=trace-pc` and without optimization (`build_covered`),
  so that `a && b` has a branch for `a`; a compiler that cannot do it gives
  the rest. Two things (`Subject`) are searched:
  * a chart alone (`chart.rs`) for how each transition happens. It runs
    thousands of times in a second.
  * an ECU beside its reference (`compare.rs`) for a difference: the chart is
    the oracle, so nobody has to write down what is right. They run in the
    engine as in any comparison, but only the two of them and on `mem://`
    buses, where the search takes the place of the other ECUs. A run takes
    some 10 ms, as embedded code is a process that starts anew, so the chart
    first runs alone with the same messages (`Alone`), and the inputs that led
    it to something new are where the comparison begins. The feedback is the
    chart's then, too.

  The studio shows a difference by running it again (`replay_contrast` with a
  `trace`, the JSON lines of `ecu://`) and opening that as a log: the report
  holds only the inputs, and the code may have changed since.

  The search is in a process of its own that writes the inputs of each run to
  a file first: they are there after a chart's code has crashed it. The report
  is what `--replay` reads, so what was found is a regression test without
  another format. LibAFL 0.16 needs a newer Rust than `rust-version`.
* **Studio**: the page is Rust (Leptos) compiled to WebAssembly in `studio/`,
  a workspace of its own so that its dependencies stay out of the library's.
  It uses `hilspy-chart` itself: what it accepts is what builds. The server
  is Python's `http.server` on the loopback interface. It compiles and runs
  native code on request, so it refuses other `Host` and `Origin` values and
  bodies that are not JSON. The run lives in the server on a `Clock` paced by
  the wall clock (speed, pause, step); the page gets the trace as server-sent
  events and keeps it, so a live run and a saved log are viewed by the same
  code (`studio/src/trace.rs`).
* **Studio without a server** (`web/`, GitHub Pages): `web/backend.js` answers
  the page's requests in the place of `_server.py`: the same paths and JSON,
  so the page is one. It asks two workers, one that runs the system and one
  that searches, each with an `engine.wasm`: `hilspy-core` for WASI
  (`wasm32-wasip1`), LibAFL included, on a virtual clock (a worker has no
  threads).
  *A chart* is compiled by clang, itself WebAssembly (`@yowasp/clang`), to a
  WebAssembly side module. `web/engine.js` loads it into the engine's memory
  and table as a system loads a shared library, so that `ecu/fmu/web.rs` calls
  it as `native.rs` calls an FMU. WebAssembly has no signals and no second
  process: code that crashes ends the engine, and `engine.js` begins a new one
  and tells the inputs it was at (the file `hilspy.fuzz` has for this, too).
  Endless loops are found by counting branches (`H_FUEL` in `fmu_runtime.c`),
  on the same hooks that count coverage.
  *FMUs to take along* need native libraries, which that clang cannot make.
  TinyCC can; it is built to WebAssembly once per target and links against the
  names of the C library only (`web/tcc/libc` has the declarations). Mach-O
  needs a signature and Apple's linker stubs: not covered.
* **Coding agents** (`python/hilspy/agent.py`, `studio/src/agent.rs`): an MCP
  server has to be a process the agent starts, and the document is in the
  page. So the server only relays: the page connects to its WebSocket on
  127.0.0.1, with a token and a checked `Origin`, and runs the tools. They work
  on the page's own state, hence with undo, and alike with and without
  hilspy.studio's server. Protocol and pairing are those of
  autoware_carla_scenario's Scenario Editor. The tools are described in
  `agent.py` and run in `agent.rs`: keep them in step
  (`tests/test_agent.py`).

* **Embedded code** (`process.rs`): an ECU can be a program, production code
  built for the host with its board functions replaced by calls of
  `python/hilspy/include/hilspy_sil.h`. It is a process of its own, so a
  crash or an endless loop is an `ecu.error` and does not take the simulation
  along, and code with globals needs no change. It takes the place of the FMU
  in a step: all time passes inside `hils_tick()`, which ends one step and
  waits for the next. The two talk in lines of text over a Unix socket in a
  directory only the user can enter. The frames go over it as well and not
  over the bus by themselves: a step then has exactly the frames that were
  there when it began, without counting them, and any bus will do, so CI
  needs no vcan. A frame is one of CAN, LIN or FlexRay with its header, or
  bytes (a datagram, a piece of a stream), as a `Packet` is: the program gets
  what the transport received, undecoded, whatever the codec. The protocol has a version (`HELLO 1`): change it with the
  header.
* **Reference** (`compare.rs`): the reference of a compared ECU is one more
  ECU of the engine, `NAME.reference`, on no bus: it is given the packets the
  compared one received and its inputs, and what it sends goes only into the
  comparison. The loop is closed by the ECU under test. Frames of both sides
  are compared as decoded from the bus, so both have its resolution. With the
  time tolerance T, frames are paired one for one within T, and a value is
  right if the reference had it at some time within T (a signal with a
  tolerance: if it is between those it had, give or take the tolerance). It
  is judged T later, when all of that is known, and stamped with the time of
  the frame.

Not covered: FMI-LS-BUS (bus frames through FMI terminals), model exchange
and scheduled execution.

## Toward the scenario library

A scenario-side "HIL bridge" opens one channel per device: each simulation
step turns ground truth (CARLA ego pose and velocity) into device traffic
(`tcp://...?listen` + `sbf` for a GNSS receiver, `can://` + `dbc:` cyclic
messages via `every()`), and decodes the device under test's output back into
observations.
A simulated LiDAR is `udp://driver:2368` + `lidar:MODEL`, sending the
raycast point cloud of each revolution. A simulated camera is
`v4l2:///dev/videoN` (v4l2loopback), sending each rendered image.

## Telemetry

`telemetry` (`src/telemetry/`) records OpenTelemetry metrics through the
global meter provider, so without one they cost a no-op call. `Channel::open`
first calls `telemetry::init_from_env` (once per process, feature `otlp`,
default on): when `OTEL_EXPORTER_OTLP_(METRICS_)ENDPOINT` is set it installs
an `SdkMeterProvider` with a `PeriodicReader` (its own thread; 5 s unless
`OTEL_METRIC_EXPORT_INTERVAL`) and the OTLP/HTTP protobuf exporter
(`opentelemetry-otlp` over blocking `reqwest`, no TLS so the wheels link no
OpenSSL), plus the host gauges (`sysinfo`, sampled on collection). A
variable it cannot honour (gRPC, another exporter) fails `open` with a
`Config` error. A Rust program may install its own provider first instead.

Each channel keeps a `ChannelMetrics` with its attributes (`bus` = URL
without the query, `scheme`, `codec`, `direction`) made once: `Inner::send`
counts messages and errors around the whole send and every packet (and its
send time) as it enters the transport, deferred clock sends included; `recv`
counts every packet the transport returns and every message the codec
decodes. A periodic thread records how late each send starts and the
deadlines it skips. Counters are cumulative, which is what Prometheus's OTLP
receiver takes. Python registers `_shutdown_telemetry` with `atexit` so the
last interval is exported.

`dashboard/` is the image the release pushes to ghcr.io: `prom/prometheus`
with the `perses` binary and plugin archives copied in (no `RUN`, so the
arm64 build needs no emulation), a shell entrypoint that runs both and stops
when either ends, and Perses provisioning (project, global Prometheus data
source, dashboard). `tests/test_dashboard.py` checks the dashboard queries
only metrics the core defines.
