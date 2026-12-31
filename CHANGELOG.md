# Changelog

## 0.2.1 - 2026-12-31

The project has a new name: cava-rs, formerly omni-cava. The
package, the binary, and the repository all use the new name now.
The config search moved with it, to
`$XDG_CONFIG_HOME/{cava-rs,cava}/config`. A config in the old
`omni-cava` directory is not read anymore, move it over by hand or
keep it in the `cava` directory, which still works. Flags, inputs,
and the config format work as before.

## 0.2.0

- Bar modes: bars, blocks, dots, wave, mirror and circle, with the
  `m` key and `--mode`.
- Named truecolor palettes along bar height: classic, rainbow,
  sunset, ocean, neon, pastel, matrix and mono, with `--palette`,
  the `p` key and the `palette` config key.
- Peak markers that hold, then fall: `--peaks`, `peak_hold`,
  `peak_fall`, the `k` key.
- Stereo layouts: mirror, split and rows, with `--stereo`, the `s`
  key and `stereo_layout` in the config.
- Presets combining mode, palette, peaks and frame rate: classic,
  neon, pastel, sunset, ocean, matrix and mono.
- Smoothing: `attack` and `release` time constants, `noise_floor`
  gate and an `autogain` switch, as config keys and flags.
- Inputs: ALSA capture, WAV and raw PCM files looped in real time,
  and raw PCM on stdin. Device choice stays `--source`.
- Hot config reload when the file changes, `hot_reload` in
  `[general]`, `--no-hot-reload` to opt out.
- `--fps` and `--bars` flags; the frame rate is capped at 240.
- Fixes from two audits: tiny terminals no longer panic in rows and
  mirror; rows works in wave, mirror and every orientation; the
  circle is symmetric and stays on screen; peak markers draw in
  wave, and `peak_fall = 0` drops them after the hold instead of
  hanging them; `release` works with `noise_reduction = 0`;
  `max_height` applies to mirror, circle and rows; idle heads off
  means wave and circle draw nothing at silence; keys and resizes
  keep the analyzer state and the peaks; the `p` key continues from
  the palette on screen; a horizontal gradient colours a column
  once and does not blend with the vertical palette; waves and
  spread stay inside their channel; huge terminals redraw only
  changed cells; autogain recovers faster after loud sound;
  `noise_floor = 100` gates everything instead of dividing by zero;
  an explicit bar count shrinks bar width and spacing before any
  bar is dropped, and odd stereo counts stay odd; mirror and rows
  halves are equal on odd heights.
- Input and config fixes: a missing or broken file is an error, not
  a silent exit; stdin is paced to real time; `--levels` ends at
  EOF and survives a closed stderr; `hot_reload = 0` can be turned
  back on in the file, and a broken edit reports once and keeps the
  old config; WAV chunks parse in any order, float and extensible
  formats decode, other formats and truncated headers are errors;
  `sample_bits = 24` works, fifo included; ALSA errors no longer
  print into the terminal, and an explicit pulse, pipewire or alsa
  method without its library or device fails with the reason; a
  missing fifo path is an error; boolean flags take `=true` and
  `=false`, `--help=x` is rejected; flag and config values are
  case-insensitive; `--fps` and `--bars` reject fractions; unknown
  config keys are errors with a line number; a missing raw target
  becomes a regular file, not a fifo; Ctrl+Z suspends and `fg`
  resumes; theme names cannot escape the themes directory;
  non-UTF8 config, source and raw target paths work; files stream
  in chunks instead of loading whole; `sample_rate` is validated
  from 8000 to 384000.

## 0.1.0

- First release: PipeWire, PulseAudio and fifo inputs, raw output,
  four orientations, gradients, smoothing and cava config support.
