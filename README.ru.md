[English](README.md)

# omni-cava

Столбики визуализатора звука в терминале. Переписал
[cava](https://github.com/karlstav/cava) на Rust под тот сетап,
которым пользуются почти все: на входе PipeWire или PulseAudio, на
выходе столбики, градиенты, сглаживание и ваш старый конфиг cava.

Работает вот что: входы pipewire, pulse и fifo, raw-вывод для баров и
скриптов, все четыре ориентации, клавиши перезагрузки и цветов. А
alsa, jack, SDL и остальные входы с выходами, которыми почти никто не
пользуется, не работают.

При воспроизведении CPU уходит 1.75% против 3.97% у оригинала. Без
звука процесс сидит на 0.31%, а оригинал в тишине жжет 7.87%.
Бинарник весит 120 КиБ, с UPX 64 КиБ, у оригинала 183 КиБ.

## Использование

```bash
omni-cava                    # конфиг по умолчанию, выход по q
omni-cava -p ~/.config/cava/config
```

Клавиши на ходу: `r` перечитывает конфиг, `c` перечитывает цвета,
`f` и `b` листают цвет столбиков и фона, `o` поворачивает столбики,
стрелки меняют чувствительность.

## Установка

Скрипт установки спросит способ, папку и нужен ли алиас `cava`:

```sh
curl -fsSL https://raw.githubusercontent.com/Zukioralian/omni-cava/main/install.sh | sh
```

На Windows:

```powershell
irm https://raw.githubusercontent.com/Zukioralian/omni-cava/main/install.ps1 | iex
```

Через Cargo:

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

Готовые архивы лежат на [странице релизов](https://github.com/Zukioralian/omni-cava/releases).

Из исходников:

```sh
git clone https://github.com/Zukioralian/omni-cava
cd omni-cava
cargo build --release
```

