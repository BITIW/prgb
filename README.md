# PRGB

PRGB (**Planar RGB**) - минимальный headerless-формат RGB8, а также готовые Rust-кодек, конвертер и терминальный viewer.

Проект состоит из двух частей:

- `prgb` library - без зависимостей, `#![no_std]`, без обязательной аллокации;
- `prgb` CLI - одна прямая зависимость `image` для чтения и записи обычных изображений.

## Физическое представление

В исходном описании `Byte` занимает весь диапазон `0..255`, поэтому выделить ещё одно 8-битное значение под `EOL` невозможно. PRGB использует компактный бинарный byte-stuffing:

- значения `0..253` и `255` - один исходный байт без изменений;
- значение `254` - два байта `fe 00`;
- `EOL` - два байта `fe 01`;
- `EOF` - физический конец файла, отдельный байт не записывается;
- после последнего значения последней B-строки нет терминатора.

`0xfe` выбран маркером вместо `0xff`, чтобы сплошной белый цвет и highlights не требовали экранирования. Никаких разделителей между обычными значениями нет.

Размер файла вычисляется точно:

```text
Size = 3 × Width × Height + Count(value == 254) + 2 × (3 × Height - 1)
```

При равномерном распределении каналов byte-stuffing добавляет около `0.39%`, плюс два байта на каждый `EOL`. Это существенно компактнее `u16`, которое всегда требует `2×` от raw RGB8. Подробная спецификация и hex-пример находятся в [FORMAT.md](FORMAT.md).

## Возможности

- строгая проверка диапазона, ширины всех строк, RGB-групп и последнего `EOF`;
- zero-copy `Prgb<'a>` поверх исходного `&[u8]`;
- borrowed-итераторы `scanlines()` и `pixels()` без промежуточного изображения;
- декодирование в предоставленный вызывающей стороной RGB8-буфер;
- потоковое кодирование через маленький `ByteSink`, также без аллокации;
- преобразование PNG, JPEG, GIF, BMP, WebP, TIFF, PNM, QOI и других форматов, поддерживаемых `image`;
- обратное преобразование PRGB в формат, выбранный по расширению выходного файла;
- ANSI truecolor viewer с Lanczos3-масштабированием на полную ширину терминала;
- `-v` для этапов open / parse / encode / decode / save / render: время, размеры, отношение размеров, MiB/s и MPix/s.

## Сборка

```bash
cargo build --release
cargo test --all-features
```

Проверка независимого `no_std`-ядра без `image`:

```bash
cargo check --lib --no-default-features
cargo tree --no-default-features
```

Во второй команде у пакета PRGB нет зависимостей.

## CLI

```text
prgb encode <INPUT> [OUTPUT.prgb] [-v]
prgb decode <INPUT.prgb> [OUTPUT.png] [-v]
prgb view   <INPUT.prgb> [--width COLUMNS] [-v]
prgb info   <INPUT.prgb> [-v]
prgb bench  [--size WIDTHxHEIGHT] [--seconds N]
```

Если выходной путь не указан, `encode` меняет расширение на `.prgb`, а `decode` - на `.png`.

### Конвертация в PRGB

```bash
prgb encode photo.png photo.prgb -v
```

`-v` выводит в `stderr`:

- исходный формат, color type и размеры;
- время открытия/декодирования и преобразования в RGB8;
- исходный, raw RGB8 и итоговый размеры;
- отношение PRGB к исходному и raw-представлению;
- время кодирования, MiB/s и MPix/s;
- количество RGB-групп, channel rows, `EOL`, escaped-значений и точный wire overhead.

Альфа-канал при приведении к RGB8 отбрасывается. JPEG и другие lossy-форматы уже содержат результат собственного сжатия с потерями; PRGB сохраняет именно декодированные RGB8-значения.

### Обратная конвертация

```bash
prgb decode photo.prgb restored.png -v
prgb decode photo.prgb restored.bmp
```

Формат результата выбирается библиотекой `image` по расширению выходного пути.

### Viewer

```bash
prgb view photo.prgb
prgb view photo.prgb --width 120 -v
```

Viewer использует ANSI 24-bit foreground/background и символ `▀`, помещая две строки изображения в одну строку терминала. Он использует всю доступную ширину, даже когда исходник меньше: сначала проверяется `--width`, затем `COLUMNS`, затем ширина запрашивается у терминала через `tput cols`; 80 колонок используются только как fallback. Увеличение и уменьшение выполняются фильтром Lanczos3 из `image`.

### Проверка файла

```bash
prgb info photo.prgb -v
```

Команда валидирует весь файл и показывает размеры, число пикселей, размер относительно packed RGB8, а также `min`, `max` и `mean` каждого канала. Подсчёт статистики идёт zero-copy итератором.

### Benchmark хоста

```bash
prgb bench
prgb bench --size 3840x2160 --seconds 2
```

`bench` измеряет верхнюю границу производительности PRGB на запустившем его хосте. По умолчанию используется детерминированный raster `1920×1080`, а каждый этап выполняется не менее одной секунды. Измеряются:

- потоковое кодирование в sink без дискового I/O;
- полная строгая валидация бинарного PRGB;
- planar → interleaved RGB8 decode уже проверенного файла;
- полный путь `validate + decode`.

Для каждого этапа выводятся sustained и peak MiB/s, sustained MPix/s и число итераций. Перед измерением выполняется warm-up и проверенный побайтовый round-trip. Также показываются модель CPU, OS/architecture, число логических CPU, рабочий набор, wire ratio и параметры теста.

Verbose-режим у `bench` включён по умолчанию, поэтому `-v` указывать не требуется. Замер однопоточный и намеренно исключает диск и внешние PNG/JPEG codec-ы. Для достоверных максимальных значений следует запускать release binary:

```bash
cargo build --release
target/release/prgb bench
```

## Library API

```rust
use prgb::{EOL_TAG, ESCAPE, Prgb};

let encoded = [
    255, 0, ESCAPE, EOL_TAG, // R
    0, 255, ESCAPE, EOL_TAG, // G
    0, 0,                    // B + physical EOF
];
let image = Prgb::parse(&encoded)?;

assert_eq!((image.width(), image.height()), (2, 1));
for pixel in image.pixels() {
    // pixel.x, pixel.y, pixel.rgb
}

let mut rgb = [0_u8; 6];
image.decode_into(&mut rgb)?;
# Ok::<(), Box<dyn core::error::Error>>(())
```

`Prgb` хранит только borrowed slice, ширину и высоту. Индексы строк и копия пикселей при разборе не создаются. `decode_into` аллоцирует ровно ноль байт; CLI выделяет output buffer только потому, что encoder-ы обычных графических форматов принимают interleaved raster.

## Ограничения формата

У PRGB намеренно нет заголовка, метаданных, сжатия, alpha, checksum, профиля цвета или защиты от повреждений. Byte-stuffing является только однозначным framing, а не сжатием. PRGB остаётся немного больше packed RGB8 и обычно больше PNG/JPEG; точное отношение всегда доступно через `-v` и `info`.

## Лицензия

[MIT](LICENSE)
