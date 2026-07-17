#![no_std]
//! A small, allocation-free codec for the PRGB planar RGB8 format.
//!
//! The wire representation is headerless binary byte-stuffing. Every channel
//! value except `0xfe` occupies one byte. `0xfe 0x00` encodes channel value
//! `254`, `0xfe 0x01` encodes `EOL`, and the physical end of the slice is
//! `EOF`.

use core::fmt;

/// Escape marker used by the binary wire format.
pub const ESCAPE: u8 = 0xfe;
/// Tag following [`ESCAPE`] to encode channel value `254`.
pub const ESCAPED_VALUE_TAG: u8 = 0x00;
/// Tag following [`ESCAPE`] to encode `EOL`.
pub const EOL_TAG: u8 = 0x01;

/// A validated, zero-copy view over a PRGB file.
#[derive(Clone, Copy, Debug)]
pub struct Prgb<'a> {
    data: &'a [u8],
    width: usize,
    height: usize,
}

impl<'a> Prgb<'a> {
    /// Validates `data` and borrows it without copying pixel data.
    pub fn parse(data: &'a [u8]) -> Result<Self, ParseError> {
        if data.is_empty() {
            return Err(ParseError::new(0, ParseErrorKind::EmptyInput));
        }

        let mut offset = 0;
        let mut row_start = 0;
        let mut row_width = 0usize;
        let mut row_count = 0usize;
        let mut width = None;

        while offset < data.len() {
            if data[offset] != ESCAPE {
                row_width = row_width
                    .checked_add(1)
                    .ok_or_else(|| ParseError::new(offset, ParseErrorKind::DimensionOverflow))?;
                offset += 1;
                continue;
            }

            let tag = *data
                .get(offset + 1)
                .ok_or_else(|| ParseError::new(offset, ParseErrorKind::TruncatedEscape))?;
            match tag {
                ESCAPED_VALUE_TAG => {
                    row_width = row_width.checked_add(1).ok_or_else(|| {
                        ParseError::new(offset, ParseErrorKind::DimensionOverflow)
                    })?;
                    offset += 2;
                }
                EOL_TAG => {
                    finish_channel_row(&mut width, &mut row_count, row_width, row_start)?;
                    offset += 2;
                    row_start = offset;
                    row_width = 0;
                }
                _ => {
                    return Err(ParseError::new(
                        offset + 1,
                        ParseErrorKind::InvalidEscapeTag { tag },
                    ));
                }
            }
        }

        if row_width == 0 {
            return Err(ParseError::new(
                data.len().saturating_sub(2),
                ParseErrorKind::TrailingEol,
            ));
        }
        finish_channel_row(&mut width, &mut row_count, row_width, row_start)?;

        if !row_count.is_multiple_of(3) {
            return Err(ParseError::new(
                data.len(),
                ParseErrorKind::IncompleteRgbGroup {
                    channel_rows: row_count,
                },
            ));
        }

        Ok(Self {
            data,
            // An empty first row is rejected by validate_channel_row.
            width: width.unwrap_or(0),
            height: row_count / 3,
        })
    }

    /// Image width in pixels.
    #[inline]
    pub const fn width(&self) -> usize {
        self.width
    }

    /// Image height in pixels.
    #[inline]
    pub const fn height(&self) -> usize {
        self.height
    }

    /// Original encoded bytes backing this view.
    #[inline]
    pub const fn as_bytes(&self) -> &'a [u8] {
        self.data
    }

    /// Number of RGB pixels.
    #[inline]
    pub const fn pixel_count(&self) -> usize {
        self.width * self.height
    }

    /// Iterates over borrowed planar scanlines without allocating.
    #[inline]
    pub fn scanlines(&self) -> Scanlines<'a> {
        Scanlines {
            lines: LineSlices::new(self.data, self.height * 3),
            y: 0,
        }
    }

    /// Iterates over interleaved RGB pixels while retaining the encoded input.
    #[inline]
    pub fn pixels(&self) -> Pixels<'a> {
        Pixels {
            lines: LineSlices::new(self.data, self.height * 3),
            r: Values::empty(),
            g: Values::empty(),
            b: Values::empty(),
            width: self.width,
            x: self.width,
            y: 0,
        }
    }

    /// Decodes into an existing interleaved RGB8 buffer.
    ///
    /// No allocation is performed. The buffer must have exactly
    /// `width * height * 3` bytes.
    pub fn decode_into(&self, output: &mut [u8]) -> Result<(), DecodeError> {
        let expected = self
            .pixel_count()
            .checked_mul(3)
            .ok_or(DecodeError::SizeOverflow)?;
        if output.len() != expected {
            return Err(DecodeError::BufferLength {
                expected,
                actual: output.len(),
            });
        }

        for (slot, pixel) in output.chunks_exact_mut(3).zip(self.pixels()) {
            slot.copy_from_slice(&pixel.rgb);
        }
        Ok(())
    }
}

/// Convenience function equivalent to [`Prgb::parse`].
#[inline]
pub fn parse(data: &[u8]) -> Result<Prgb<'_>, ParseError> {
    Prgb::parse(data)
}

fn finish_channel_row(
    width: &mut Option<usize>,
    row_count: &mut usize,
    found: usize,
    offset: usize,
) -> Result<(), ParseError> {
    if found == 0 {
        return Err(ParseError::new(offset, ParseErrorKind::EmptyChannelRow));
    }
    match *width {
        None => *width = Some(found),
        Some(expected) if found != expected => {
            return Err(ParseError::new(
                offset,
                ParseErrorKind::WidthMismatch { expected, found },
            ));
        }
        Some(_) => {}
    }
    *row_count = row_count
        .checked_add(1)
        .ok_or_else(|| ParseError::new(offset, ParseErrorKind::DimensionOverflow))?;
    Ok(())
}

/// A precise validation failure with byte offset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParseError {
    offset: usize,
    kind: ParseErrorKind,
}

impl ParseError {
    const fn new(offset: usize, kind: ParseErrorKind) -> Self {
        Self { offset, kind }
    }

    /// Zero-based byte offset at which validation failed.
    #[inline]
    pub const fn offset(&self) -> usize {
        self.offset
    }

    /// The validation rule that failed.
    #[inline]
    pub const fn kind(&self) -> ParseErrorKind {
        self.kind
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid PRGB at byte {}: {}", self.offset, self.kind)
    }
}

impl core::error::Error for ParseError {}

/// Categories of strict PRGB validation errors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParseErrorKind {
    EmptyInput,
    EmptyChannelRow,
    TruncatedEscape,
    InvalidEscapeTag { tag: u8 },
    WidthMismatch { expected: usize, found: usize },
    IncompleteRgbGroup { channel_rows: usize },
    TrailingEol,
    DimensionOverflow,
}

impl fmt::Display for ParseErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::EmptyInput => f.write_str("the file is empty"),
            Self::EmptyChannelRow => f.write_str("a channel row contains no values"),
            Self::TruncatedEscape => f.write_str("escape marker is missing its tag byte"),
            Self::InvalidEscapeTag { tag } => {
                write!(f, "invalid tag 0x{tag:02x} after escape marker")
            }
            Self::WidthMismatch { expected, found } => write!(
                f,
                "channel row has {found} values, but the first row has {expected}"
            ),
            Self::IncompleteRgbGroup { channel_rows } => write!(
                f,
                "{channel_rows} channel rows do not form complete R/G/B groups"
            ),
            Self::TrailingEol => f.write_str("the final B row must end at EOF, not EOL"),
            Self::DimensionOverflow => f.write_str("image dimensions overflow usize"),
        }
    }
}

/// A borrowed RGB scanline in planar form.
#[derive(Clone, Copy, Debug)]
pub struct Scanline<'a> {
    pub y: usize,
    r: &'a [u8],
    g: &'a [u8],
    b: &'a [u8],
}

impl<'a> Scanline<'a> {
    #[inline]
    pub fn red(&self) -> Values<'a> {
        Values::new(self.r)
    }

    #[inline]
    pub fn green(&self) -> Values<'a> {
        Values::new(self.g)
    }

    #[inline]
    pub fn blue(&self) -> Values<'a> {
        Values::new(self.b)
    }

    /// Returns the encoded binary bytes for the three channel rows, excluding EOL.
    #[inline]
    pub const fn encoded_rows(&self) -> [&'a [u8]; 3] {
        [self.r, self.g, self.b]
    }
}

/// Iterator over planar RGB scanlines.
#[derive(Clone, Debug)]
pub struct Scanlines<'a> {
    lines: LineSlices<'a>,
    y: usize,
}

impl<'a> Iterator for Scanlines<'a> {
    type Item = Scanline<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let r = self.lines.next()?;
        let g = self.lines.next()?;
        let b = self.lines.next()?;
        let y = self.y;
        self.y += 1;
        Some(Scanline { y, r, g, b })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.lines.remaining_lines / 3;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for Scanlines<'_> {}

/// Iterator over values in one already-validated encoded channel row.
#[derive(Clone, Debug)]
pub struct Values<'a> {
    remaining: &'a [u8],
}

impl<'a> Values<'a> {
    const fn new(row: &'a [u8]) -> Self {
        Self { remaining: row }
    }

    const fn empty() -> Self {
        Self { remaining: &[] }
    }
}

impl Iterator for Values<'_> {
    type Item = u8;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining.is_empty() {
            return None;
        }
        if self.remaining[0] == ESCAPE {
            debug_assert_eq!(self.remaining.get(1), Some(&ESCAPED_VALUE_TAG));
            self.remaining = &self.remaining[2..];
            Some(ESCAPE)
        } else {
            let value = self.remaining[0];
            self.remaining = &self.remaining[1..];
            Some(value)
        }
    }
}

/// One decoded pixel and its coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pixel {
    pub x: usize,
    pub y: usize,
    pub rgb: [u8; 3],
}

/// Streaming, allocation-free pixel iterator.
#[derive(Clone, Debug)]
pub struct Pixels<'a> {
    lines: LineSlices<'a>,
    r: Values<'a>,
    g: Values<'a>,
    b: Values<'a>,
    width: usize,
    x: usize,
    y: usize,
}

impl<'a> Iterator for Pixels<'a> {
    type Item = Pixel;

    fn next(&mut self) -> Option<Self::Item> {
        if self.x == self.width {
            self.r = Values::new(self.lines.next()?);
            self.g = Values::new(self.lines.next()?);
            self.b = Values::new(self.lines.next()?);
            self.x = 0;
        }

        let pixel = Pixel {
            x: self.x,
            y: self.y,
            rgb: [self.r.next()?, self.g.next()?, self.b.next()?],
        };
        self.x += 1;
        if self.x == self.width {
            self.y += 1;
        }
        Some(pixel)
    }
}

#[derive(Clone, Debug)]
struct LineSlices<'a> {
    remaining: &'a [u8],
    remaining_lines: usize,
}

impl<'a> LineSlices<'a> {
    const fn new(data: &'a [u8], line_count: usize) -> Self {
        Self {
            remaining: data,
            remaining_lines: line_count,
        }
    }

    fn next(&mut self) -> Option<&'a [u8]> {
        if self.remaining_lines == 0 {
            return None;
        }
        let mut end = 0;
        while end < self.remaining.len() {
            if self.remaining[end] != ESCAPE {
                end += 1;
                continue;
            }
            // The full stream was validated before this iterator was built.
            if self.remaining[end + 1] == EOL_TAG {
                break;
            }
            debug_assert_eq!(self.remaining[end + 1], ESCAPED_VALUE_TAG);
            end += 2;
        }
        let line = &self.remaining[..end];
        self.remaining = if end == self.remaining.len() {
            &[]
        } else {
            &self.remaining[end + 2..]
        };
        self.remaining_lines -= 1;
        Some(line)
    }
}

/// Minimal output abstraction, usable in `no_std` without `std::io`.
pub trait ByteSink {
    type Error;

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error>;
}

/// Streaming encoder errors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncodeError<E> {
    InvalidDimensions,
    SizeOverflow,
    BufferLength { expected: usize, actual: usize },
    Sink(E),
}

impl<E: fmt::Display> fmt::Display for EncodeError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions => f.write_str("PRGB dimensions must be at least 1x1"),
            Self::SizeOverflow => f.write_str("image dimensions overflow usize"),
            Self::BufferLength { expected, actual } => {
                write!(f, "RGB buffer has {actual} bytes; expected {expected}")
            }
            Self::Sink(error) => write!(f, "failed to write PRGB: {error}"),
        }
    }
}

impl<E: core::error::Error> core::error::Error for EncodeError<E> {}

/// Encodes interleaved RGB8 data into canonical PRGB without allocating.
pub fn encode_rgb8<S: ByteSink>(
    width: usize,
    height: usize,
    rgb: &[u8],
    sink: &mut S,
) -> Result<(), EncodeError<S::Error>> {
    if width == 0 || height == 0 {
        return Err(EncodeError::InvalidDimensions);
    }
    let expected = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or(EncodeError::SizeOverflow)?;
    if rgb.len() != expected {
        return Err(EncodeError::BufferLength {
            expected,
            actual: rgb.len(),
        });
    }

    let mut output = EncodeBuffer::new(sink);
    for y in 0..height {
        for channel in 0..3 {
            for x in 0..width {
                let value = rgb[(y * width + x) * 3 + channel];
                output.push_value(value).map_err(EncodeError::Sink)?;
            }
            if y + 1 != height || channel != 2 {
                output.push_eol().map_err(EncodeError::Sink)?;
            }
        }
    }
    output.finish().map_err(EncodeError::Sink)?;
    Ok(())
}

const ENCODE_BUFFER_SIZE: usize = 4096;

struct EncodeBuffer<'a, S: ByteSink> {
    sink: &'a mut S,
    bytes: [u8; ENCODE_BUFFER_SIZE],
    len: usize,
}

impl<'a, S: ByteSink> EncodeBuffer<'a, S> {
    fn new(sink: &'a mut S) -> Self {
        Self {
            sink,
            bytes: [0; ENCODE_BUFFER_SIZE],
            len: 0,
        }
    }

    #[inline]
    fn push_value(&mut self, value: u8) -> Result<(), S::Error> {
        if value == ESCAPE {
            self.push_pair(ESCAPE, ESCAPED_VALUE_TAG)
        } else {
            self.push_byte(value)
        }
    }

    #[inline]
    fn push_eol(&mut self) -> Result<(), S::Error> {
        self.push_pair(ESCAPE, EOL_TAG)
    }

    #[inline]
    fn push_byte(&mut self, byte: u8) -> Result<(), S::Error> {
        if self.len == self.bytes.len() {
            self.flush()?;
        }
        self.bytes[self.len] = byte;
        self.len += 1;
        Ok(())
    }

    #[inline]
    fn push_pair(&mut self, first: u8, second: u8) -> Result<(), S::Error> {
        if self.bytes.len() - self.len < 2 {
            self.flush()?;
        }
        self.bytes[self.len] = first;
        self.bytes[self.len + 1] = second;
        self.len += 2;
        Ok(())
    }

    #[inline]
    fn flush(&mut self) -> Result<(), S::Error> {
        if self.len != 0 {
            self.sink.write_all(&self.bytes[..self.len])?;
            self.len = 0;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), S::Error> {
        self.flush()
    }
}

/// Buffer-related errors from [`Prgb::decode_into`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeError {
    SizeOverflow,
    BufferLength { expected: usize, actual: usize },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::SizeOverflow => f.write_str("decoded RGB size overflows usize"),
            Self::BufferLength { expected, actual } => {
                write!(f, "output buffer has {actual} bytes; expected {expected}")
            }
        }
    }
}

impl core::error::Error for DecodeError {}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;

    struct VecSink(std::vec::Vec<u8>);

    impl ByteSink for VecSink {
        type Error = core::convert::Infallible;

        fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
            self.0.extend_from_slice(bytes);
            Ok(())
        }
    }

    #[test]
    fn parses_documented_two_by_two_example() {
        #[rustfmt::skip]
        let bytes = [
            255, 0, ESCAPE, EOL_TAG,
            0, 255, ESCAPE, EOL_TAG,
            0, 0, ESCAPE, EOL_TAG,
            0, 255, ESCAPE, EOL_TAG,
            255, 0, ESCAPE, EOL_TAG,
            0, 0,
        ];
        let image = Prgb::parse(&bytes).unwrap();
        assert_eq!((image.width(), image.height()), (2, 2));
        let pixels: std::vec::Vec<_> = image.pixels().map(|pixel| pixel.rgb).collect();
        assert_eq!(pixels, [[255, 0, 0], [0, 255, 0], [0, 255, 0], [255, 0, 0]]);
    }

    #[test]
    fn round_trip_rgb8() {
        let rgb = [0, 1, 254, 10, 20, 255, 40, 50, 60, 70, 80, 90];
        let mut sink = VecSink(std::vec::Vec::new());
        encode_rgb8(2, 2, &rgb, &mut sink).unwrap();
        #[rustfmt::skip]
        assert_eq!(sink.0, [
            0, 10, ESCAPE, EOL_TAG,
            1, 20, ESCAPE, EOL_TAG,
            ESCAPE, ESCAPED_VALUE_TAG, 255, ESCAPE, EOL_TAG,
            40, 70, ESCAPE, EOL_TAG,
            50, 80, ESCAPE, EOL_TAG,
            60, 90,
        ]);

        let image = parse(&sink.0).unwrap();
        let mut decoded = [0; 12];
        image.decode_into(&mut decoded).unwrap();
        assert_eq!(decoded, rgb);
    }

    #[test]
    fn accepts_minimal_images() {
        for (data, expected) in [
            (&[0, ESCAPE, EOL_TAG, 0, ESCAPE, EOL_TAG, 0][..], [0, 0, 0]),
            (
                &[255, ESCAPE, EOL_TAG, 255, ESCAPE, EOL_TAG, 255][..],
                [255, 255, 255],
            ),
            (
                &[255, ESCAPE, EOL_TAG, 0, ESCAPE, EOL_TAG, 0][..],
                [255, 0, 0],
            ),
        ] {
            let image = parse(data).unwrap();
            assert_eq!((image.width(), image.height()), (1, 1));
            assert_eq!(image.pixels().next().unwrap().rgb, expected);
        }
    }

    #[test]
    fn rejects_invalid_files() {
        let cases = [
            (&b""[..], ParseErrorKind::EmptyInput),
            (
                &[0, ESCAPE, EOL_TAG, 0, ESCAPE, EOL_TAG, 0, ESCAPE, EOL_TAG][..],
                ParseErrorKind::TrailingEol,
            ),
            (
                &[0, 1, ESCAPE, EOL_TAG, 0, ESCAPE, EOL_TAG, 0, 1][..],
                ParseErrorKind::WidthMismatch {
                    expected: 2,
                    found: 1,
                },
            ),
            (
                &[0, ESCAPE, EOL_TAG, 0, ESCAPE, EOL_TAG, 0, ESCAPE][..],
                ParseErrorKind::TruncatedEscape,
            ),
            (
                &[0, ESCAPE, EOL_TAG, 0, ESCAPE, EOL_TAG, 0, ESCAPE, 2][..],
                ParseErrorKind::InvalidEscapeTag { tag: 2 },
            ),
            (&[ESCAPE, EOL_TAG][..], ParseErrorKind::EmptyChannelRow),
            (
                &[0, ESCAPE, EOL_TAG, 0][..],
                ParseErrorKind::IncompleteRgbGroup { channel_rows: 2 },
            ),
        ];
        for (data, kind) in cases {
            assert_eq!(parse(data).unwrap_err().kind(), kind);
        }
    }

    #[test]
    fn scanlines_borrow_the_input() {
        let bytes = [
            1,
            2,
            ESCAPE,
            EOL_TAG,
            3,
            ESCAPE,
            ESCAPED_VALUE_TAG,
            ESCAPE,
            EOL_TAG,
            5,
            6,
        ];
        let image = parse(&bytes).unwrap();
        let line = image.scanlines().next().unwrap();
        assert_eq!(
            line.encoded_rows(),
            [&bytes[0..2], &bytes[4..7], &bytes[9..11]]
        );
        assert_eq!(line.red().collect::<std::vec::Vec<_>>(), [1, 2]);
        assert_eq!(line.green().collect::<std::vec::Vec<_>>(), [3, 254]);
    }

    #[test]
    fn buffered_encoder_handles_escape_pairs_across_flushes() {
        let width = 2049;
        let rgb = std::vec![ESCAPE; width * 3];
        let mut sink = VecSink(std::vec::Vec::new());
        encode_rgb8(width, 1, &rgb, &mut sink).unwrap();

        // Every 0xfe value needs one extra byte; a 1-row image has two EOLs.
        assert_eq!(sink.0.len(), rgb.len() * 2 + 4);
        let image = parse(&sink.0).unwrap();
        let mut decoded = std::vec![0; rgb.len()];
        image.decode_into(&mut decoded).unwrap();
        assert_eq!(decoded, rgb);
    }
}
