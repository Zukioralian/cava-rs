[Русский](README.ru.md)

# omni-cava

![omni-cava](docs/images/banner.svg)

Audio visualizer bars in your terminal. A Rust rewrite of
[cava](https://github.com/karlstav/cava) for the setup most people
actually run: PipeWire or PulseAudio in, bars out, gradients,
smoothing, your existing cava config.

Version 0.2.0 adds bar modes, named palettes, peak markers, stereo
layouts, presets, attack and release times, a noise floor, ALSA, file
and stdin inputs, and hot config reload.

What works: pipewire, pulse, alsa, fifo, file and stdin inputs, raw
output for bars and scripts, all four orientations, reload and color
keys. What does not: jack, SDL and the other inputs and outputs
almost nobody uses.

CPU at playback is 1.75% against 3.97% for the original. With no
sound it sits at 0.31% where the original burns 7.87%. The binary is
142 KiB built small, against 183 KiB for the original. One
dependency: `libc`. The audio libraries load at runtime, so a
Pulse-only or ALSA-only system still runs the same binary.

## Usage

```bash
omni-cava                    # default config, q to quit
omni-cava -p ~/.config/cava/config
omni-cava --preset neon      # mirrored bars, neon palette, peaks
omni-cava --mode circle --palette ocean
omni-cava --mode wave --stereo rows
omni-cava --method file --source track.wav
ffmpeg -v quiet -i track.mp3 -f s16le -ar 48000 -ac 2 - | omni-cava --method stdin
omni-cava --method alsa --source default
```

Modes: `bars` with eighth-block steps, `blocks` with whole cells,
`dots`, `wave` as a line over the bar tops, `mirror` growing from
the centre both ways, and `circle` as a radial spectrum. Palettes
run along bar height in truecolor: `classic`, `rainbow`, `sunset`,
`ocean`, `neon`, `pastel`, `matrix`, `mono`. Presets combine mode,
palette, peaks and frame rate: `classic`, `neon`, `pastel`,
`sunset`, `ocean`, `matrix`, `mono`.

Stereo layouts: `mirror` is the classic cava row, left channel
reversed on the left half. `split` keeps both channels in ascending
order side by side. `rows` gives each channel its own half of the
screen, left growing up from the centre, right growing down. Rows
works in every mode and orientation: wave draws a line per channel,
mirror mirrors inside each half, and turning the orientation turns
the split with it.

Peak markers hold for `peak_hold` milliseconds, then fall at
`peak_fall` full-scale heights per second. `--peaks` turns them on.
`peak_fall = 0` drops the marker to the current level as soon as the
hold ends. Markers draw in wave mode too.

Keys while it runs: `r` reloads the config, `c` reloads colors,
`f` and `b` cycle foreground and background, `o` rotates the bars,
`m` cycles the mode, `p` cycles the palette from the one on screen,
`s` cycles the stereo layout, `k` toggles peaks, arrows change
sensitivity and bar count. Ctrl+Z suspends to the shell, `fg`
brings the bars back.

## Inputs

`auto` tries PipeWire, then PulseAudio, then ALSA. `--source auto`
is the default output monitor, `auto_input` is the default
microphone, anything else is a device or monitor name. ALSA capture
follows `~/.asoundrc`; capturing what plays needs a loopback device
there, the same as with the original.

`fifo` reads raw PCM from a pipe, mpd style; the fifo has to exist,
a missing path is an error, not a silent wait. `file` plays a WAV
file (8, 16, 24 or 32-bit PCM or float, mono or stereo) or raw PCM,
streamed in chunks and looped at real-time speed. A missing or
broken file is an error with a message, not a quiet exit. `stdin`
reads raw interleaved PCM from a pipe and paces it to real time, so
a fast producer does not lose sound; the terminal keys are
unavailable there, Ctrl+C still quits. Sample rate and bit depth
for fifo, file and stdin come from `sample_rate` (8000 to 384000)
and `sample_bits` (8, 16, 24 or 32) in the config, or from the WAV
header. An explicit `--method pulse`, `pipewire` or `alsa` with no
such library or device fails with the reason instead of retrying in
silence; `auto` tries the next backend.

## Config

The config file is the cava config you already have:
`$XDG_CONFIG_HOME/{omni-cava,cava}/config`, or the path from `-p`.
It reloads by itself when the file changes; `hot_reload = 0` in
`[general]` turns that off, and turning it back to `1` in the file
takes effect without a restart. The `r` key always works. A broken
edit keeps the old config and prints the error once. Command line
options win over the file, including after a reload. Unknown
sections and keys are errors with a line number, so a typo does not
pass in silence.

New keys on top of the cava set:

```ini
[general]
preset = neon
fps = 60
hot_reload = 1

[output]
mode = mirror
stereo_layout = rows
peaks = 1
peak_hold = 500
peak_fall = 0.5

[color]
palette = neon

[smoothing]
attack = 10
release = 200
noise_floor = 5
autogain = 1
```

A preset is the base layer: explicit keys override it wherever they
appear in the file. `attack` and `release` are time constants in
milliseconds; 0 keeps the old `noise_reduction` behaviour, and a
set `release` works even with `noise_reduction = 0`.
`noise_floor` gates bars below that percent of full scale.
`framerate` still works and is capped at 240. An explicit bar count
is kept: bar width and spacing shrink to fit it before any bar is
dropped. With `horizontal_gradient` on, colour comes from the
position along the bar row alone; it does not blend with the
vertical palette. A missing raw output target is created as a
regular file; an existing fifo is used as a fifo.

## Build

```bash
cargo build --release
./build-small.sh   # nightly build-std, plus a UPX-packed copy
```

MIT.
