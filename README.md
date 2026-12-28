[Русский](README.ru.md)

# omni-cava

![omni-cava](docs/images/banner.svg)

Audio visualizer bars in your terminal. A Rust rewrite of
[cava](https://github.com/karlstav/cava) for the setup most people
actually run: PipeWire or PulseAudio in, bars out, gradients,
smoothing, your existing cava config.

What works: pipewire, pulse and fifo inputs, raw output for bars and
scripts, all four orientations, reload and color keys. What does not:
alsa, jack, SDL and the other inputs and outputs almost nobody uses.

CPU at playback is 1.75% against 3.97% for the original. With no
sound it sits at 0.31% where the original burns 7.87%. The binary is
120 KiB, 64 KiB packed with UPX, against 183 KiB for the original.

## Usage

```bash
omni-cava                    # default config, q to quit
omni-cava -p ~/.config/cava/config
```

Keys while it runs: `r` reloads the config, `c` reloads colors,
`f` and `b` cycle foreground and background, `o` rotates the bars,
arrows change sensitivity.

## Install

With Cargo:

```sh
cargo install omni-cava
```

Homebrew:

```sh
brew install Zukioralian/tap/omni-cava
```

mise:

```sh
mise use -g github:Zukioralian/omni-cava
```

Ready-made archives are on the [releases page](https://github.com/Zukioralian/omni-cava/releases).

From source:

```sh
git clone https://github.com/Zukioralian/omni-cava
cd omni-cava
cargo build --release
```

