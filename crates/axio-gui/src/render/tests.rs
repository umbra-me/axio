use super::csv::{self, Grid};
use super::image::{self, Format, ImageError, Sniffed};
use super::table::{self, Align};
use super::{Kind, RenderMode, decide, remote_urls};
use std::io::{self, Read};

// GFM tables.

fn table(text: &str) -> table::Table {
    let lines: Vec<&str> = text.lines().collect();
    let (table, used) = table::parse(&lines).expect("a table");
    assert!(used <= lines.len());
    table
}

#[test]
fn a_table_has_header_alignment_and_rows() {
    let t = table("| a | b | c | d |\n|---|:--|:-:|--:|\n| 1 | 2 | 3 | 4 |\n");
    assert_eq!(t.header, ["a", "b", "c", "d"]);
    assert_eq!(
        t.align,
        [Align::None, Align::Left, Align::Center, Align::Right]
    );
    assert_eq!(t.rows, [["1", "2", "3", "4"]]);
    assert_eq!((t.more_rows, t.more_columns), (0, 0));
}

#[test]
fn outer_pipes_are_optional() {
    let t = table("a | b\n--- | ---\nc | d");
    assert_eq!(t.header, ["a", "b"]);
    assert_eq!(t.rows, [["c", "d"]]);
}

#[test]
fn an_escaped_pipe_stays_in_its_cell() {
    let t = table("| a | b |\n|---|---|\n| x \\| y | z |");
    assert_eq!(t.rows, [["x | y", "z"]]);
}

#[test]
fn a_pipe_in_inline_code_splits_unless_escaped_as_on_github() {
    let t = table("| a | b |\n|---|---|\n| `x\\|y` | z |\n| `p|q` |");
    assert_eq!(t.rows[0], ["`x|y`", "z"]);
    assert_eq!(t.rows[1], ["`p", "q`"]);
}

#[test]
fn an_escaped_backslash_does_not_escape_the_pipe() {
    let t = table("| a | b |\n|---|---|\n| x\\\\| y |");
    assert_eq!(t.rows, [["x\\\\", "y"]]);
}

#[test]
fn ragged_rows_are_padded_or_cut_to_the_header() {
    let t = table("| a | b | c |\n|---|---|---|\n| 1 |\n| 1 | 2 | 3 | 4 | 5 |");
    assert_eq!(t.rows[0], ["1", "", ""]);
    assert_eq!(t.rows[1], ["1", "2", "3"]);
}

#[test]
fn a_header_and_delimiter_of_different_widths_is_not_a_table() {
    assert!(table::parse(&["| a | b |", "|---|"]).is_none());
}

#[test]
fn a_bad_delimiter_row_is_not_a_table() {
    for delimiter in ["| a- | b |", "|:-:-|---|", "| | --- |", "|---|x|"] {
        assert!(
            table::parse(&["| a | b |", delimiter]).is_none(),
            "{delimiter}"
        );
    }
}

#[test]
fn a_setext_heading_is_not_a_table() {
    assert!(table::parse(&["Title", "---"]).is_none());
}

#[test]
fn a_single_column_table_needs_a_pipe() {
    let t = table("| a |\n| --- |\n| b |");
    assert_eq!(t.header, ["a"]);
    assert_eq!(t.rows, [["b"]]);
}

#[test]
fn a_table_ends_at_a_blank_line_or_another_block() {
    let lines = ["| a |", "|---|", "| 1 |", "bar", "", "after"];
    let (t, used) = table::parse(&lines).unwrap();
    assert_eq!(t.rows, [["1"], ["bar"]]);
    assert_eq!(used, 4);
    for next in ["> quote", "# heading", "```", "~~~"] {
        let (_, used) = table::parse(&["| a |", "|---|", "| 1 |", next]).unwrap();
        assert_eq!(used, 3, "{next}");
    }
}

#[test]
fn a_table_with_no_body_has_no_rows() {
    let t = table("| a | b |\n| - | - |");
    assert!(t.rows.is_empty());
}

#[test]
fn columns_past_the_cap_are_dropped_and_counted() {
    let n = table::MAX_COLUMNS + 6;
    let header = format!("|{}", "h|".repeat(n));
    let delimiter = format!("|{}", "-|".repeat(n));
    let row = format!("|{}", "x|".repeat(n));
    let (t, _) = table::parse(&[&header, &delimiter, &row]).unwrap();
    assert_eq!(t.header.len(), table::MAX_COLUMNS);
    assert_eq!(t.align.len(), table::MAX_COLUMNS);
    assert_eq!(t.rows[0].len(), table::MAX_COLUMNS);
    assert_eq!(t.more_columns, 6);
}

#[test]
fn a_wide_row_does_not_retain_storage_for_discarded_cells() {
    let row = "x|".repeat(4096);
    let (t, _) = table::parse(&["| one |", "| - |", &row]).unwrap();
    assert_eq!(t.rows[0], ["x"]);
    assert!(t.rows[0].capacity() <= table::MAX_COLUMNS);

    let header = "h|".repeat(4096);
    let delimiter = "-|".repeat(4096);
    assert!(table::parse(&[&header, &format!("{delimiter}bad|")]).is_none());
    assert!(table::parse(&[&format!("{header}h|"), &format!("{delimiter}bad|")]).is_none());
    assert!(table::parse(&[&format!("{header}h|"), &delimiter]).is_none());
}

#[test]
fn rows_past_the_cap_are_counted_with_a_marker() {
    let mut lines = vec!["| a |", "|---|"];
    lines.extend(std::iter::repeat_n("| x |", table::MAX_ROWS + 3));
    let (t, used) = table::parse(&lines).unwrap();
    assert_eq!(t.rows.len(), table::MAX_ROWS);
    assert_eq!(t.more_rows, 3);
    assert_eq!(used, lines.len());
    assert_eq!(t.more_rows_label().as_deref(), Some("3 more rows"));
    assert_eq!(table("|a|\n|-|\n|b|").more_rows_label(), None);
}

// CSV and TSV.

fn grid(text: &[u8]) -> Grid {
    csv::read(text, None).unwrap()
}

#[test]
fn csv_reads_quoted_fields_and_escaped_quotes() {
    let g = grid(b"name,quote\r\n\"Smith, J\",\"say \"\"hi\"\"\"\r\n");
    assert_eq!(g.delimiter, b',');
    assert_eq!(g.rows, [["name", "quote"], ["Smith, J", "say \"hi\""]]);
    assert_eq!(g.error, None);
}

#[test]
fn csv_keeps_newlines_inside_quotes() {
    let g = grid(b"a,b\n\"one\r\ntwo\",3\nx,y");
    assert_eq!(g.rows, [["a", "b"], ["one\r\ntwo", "3"], ["x", "y"]]);
}

#[test]
fn csv_skips_a_bom() {
    let g = grid(b"\xEF\xBB\xBFa,b\n1,2\n");
    assert_eq!(g.rows[0], ["a", "b"]);
}

#[test]
fn csv_keeps_empty_fields_and_quoted_empty_lines() {
    let g = grid(b"a,,c\n\n\"\"\n,\n");
    assert_eq!(g.rows, vec![vec!["a", "", "c"], vec![""], vec!["", ""]]);
}

#[test]
fn csv_keeps_a_stray_quote_inside_a_bare_field() {
    let g = grid(b"size,unit\n5\",inch\n");
    assert_eq!(g.rows[1], ["5\"", "inch"]);
    assert_eq!(g.error, None);
}

#[test]
fn csv_sniffs_semicolons_and_tabs() {
    assert_eq!(grid(b"a;b;c\n1,5;2,5;3\n").delimiter, b';');
    assert_eq!(grid(b"a;b;c\n1,5;2,5;3\n").rows[1], ["1,5", "2,5", "3"]);
    assert_eq!(grid(b"a\tb\n\"x,y\"\t2\n").delimiter, b'\t');
    assert_eq!(grid(b"a,b;c\n1,2;3\n").delimiter, b',');
    assert_eq!(grid(b"just one column\n").delimiter, b',');
}

#[test]
fn csv_sniffing_ignores_delimiters_inside_quotes() {
    let g = grid(b"\"a;b;c\",d\n\"e;f;g\",h\n");
    assert_eq!(g.delimiter, b',');
    assert_eq!(g.rows[0], ["a;b;c", "d"]);
}

#[test]
fn a_given_delimiter_is_used() {
    let g = csv::read(&b"a,b\tc\n"[..], Some(b'\t')).unwrap();
    assert_eq!(g.rows, [["a,b", "c"]]);
}

#[test]
fn an_unclosed_quote_keeps_the_rows_before_it_and_reports() {
    let g = grid(b"a,b\n1,2\n\"open,3\n4,5\n");
    assert_eq!(g.rows, [["a", "b"], ["1", "2"]]);
    let error = g.error.unwrap();
    assert_eq!(error.line, 3);
    assert!(error.reason.contains("quote"), "{}", error.reason);
}

#[test]
fn text_after_a_closing_quote_keeps_the_rows_before_it_and_reports() {
    let g = grid(b"a,b\n\"x\"y,2\n3,4\n");
    assert_eq!(g.rows, [["a", "b"]]);
    assert_eq!(g.error.unwrap().line, 2);
}

#[test]
fn invalid_utf8_is_replaced_not_refused() {
    let g = grid(b"a,\xFF\n");
    assert_eq!(g.rows[0], ["a", "\u{FFFD}"]);
}

#[test]
fn a_long_cell_is_cut_on_a_char_boundary() {
    let mut text = "é".repeat(csv::CELL_CAP).into_bytes();
    text.extend_from_slice(b",b\n");
    let g = grid(&text);
    let cell = &g.rows[0][0];
    assert!(cell.len() <= csv::CELL_CAP);
    assert!(cell.len() >= csv::CELL_CAP - 1);
    assert!(cell.chars().all(|c| c == 'é'));
    assert_eq!(g.rows[0][1], "b");
    assert_eq!(g.cut_cells, 1);
}

#[test]
fn csv_columns_and_rows_past_the_caps_are_counted() {
    let wide = vec!["x"; table::MAX_COLUMNS + 2].join(",");
    let mut text = format!("{wide}\n");
    for _ in 0..table::MAX_ROWS + 4 {
        text.push_str("1\n");
    }
    let g = grid(text.as_bytes());
    assert_eq!(g.rows[0].len(), table::MAX_COLUMNS);
    assert_eq!(g.more_columns, 2);
    assert_eq!(g.rows.len(), table::MAX_ROWS);
    assert_eq!(g.more_rows, 5);
}

/// A synthetic CSV of `len` bytes that counts what is read from it.
struct Synthetic {
    len: u64,
    read: u64,
}

impl Read for Synthetic {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        const ROW: &[u8] = b"alpha,beta,\"ga\nmma\"\n";
        let n = (self.len - self.read).min(buf.len() as u64) as usize;
        for (i, byte) in buf[..n].iter_mut().enumerate() {
            *byte = ROW[((self.read as usize) + i) % ROW.len()];
        }
        self.read += n as u64;
        Ok(n)
    }
}

#[test]
fn a_9_mib_csv_stops_at_the_byte_cap() {
    let mut source = Synthetic {
        len: 9 * 1024 * 1024,
        read: 0,
    };
    let g = csv::read(&mut source, None).unwrap();
    assert!(g.truncated);
    assert!(source.read <= csv::BYTE_CAP + 1, "read {}", source.read);
    assert_eq!(g.error, None, "a cut record is not malformed");
    assert_eq!(g.rows.len(), table::MAX_ROWS);
    let records = (csv::BYTE_CAP / 20) as usize;
    assert_eq!(g.rows.len() + g.more_rows, records);
    assert_eq!(g.rows[0], ["alpha", "beta", "ga\nmma"]);
}

#[test]
fn a_csv_under_the_cap_is_not_truncated() {
    assert!(!grid(b"a,b\n").truncated);
}

#[test]
fn a_failing_reader_is_an_error() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("gone"))
        }
    }
    assert!(csv::read(Broken, None).is_err());
}

#[test]
fn hostile_csv_never_panics() {
    let inputs: [&[u8]; 9] = [
        b"",
        b"\"",
        b"\"\"\"",
        b",,,\r\r\r\n\n",
        b"\r",
        b"\"a\"\"",
        b"\xEF\xBB",
        b"a\0b,\xC3",
        b"\"x\"\r",
    ];
    for input in inputs {
        let _ = grid(input);
    }
}

// Images. Each fixture stops right after the size, so every shorter
// prefix of it is a truncated header.

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out
}

fn gif(width: u16, height: u16) -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out
}

fn jpeg(sof: u8, width: u16, height: u16) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    // An APP0 segment and a stray fill byte before the frame.
    out.extend_from_slice(&[0xFF, 0xE0, 0, 6, b'J', b'F', b'I', b'F']);
    out.extend_from_slice(&[0xFF, 0xFF, sof, 0, 11, 8]);
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out
}

fn riff(chunk: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = b"RIFF\0\0\0\0WEBP".to_vec();
    out.extend_from_slice(chunk);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    out
}

fn webp_lossy(width: u16, height: u16) -> Vec<u8> {
    let mut body = vec![0, 0, 0, 0x9D, 0x01, 0x2A];
    body.extend_from_slice(&width.to_le_bytes());
    body.extend_from_slice(&height.to_le_bytes());
    riff(b"VP8 ", &body)
}

fn webp_lossless(width: u32, height: u32) -> Vec<u8> {
    let bits = (width - 1) | ((height - 1) << 14);
    let mut body = vec![0x2F];
    body.extend_from_slice(&bits.to_le_bytes());
    riff(b"VP8L", &body)
}

fn webp_extended(width: u32, height: u32) -> Vec<u8> {
    let mut body = vec![0, 0, 0, 0];
    body.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    body.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    riff(b"VP8X", &body)
}

fn bmp(width: i32, height: i32) -> Vec<u8> {
    let mut out = b"BM".to_vec();
    out.extend_from_slice(&[0; 12]);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out
}

fn ico(sizes: &[(u8, u8)]) -> Vec<u8> {
    let mut out = vec![0, 0, 1, 0];
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    for (w, h) in sizes {
        out.extend_from_slice(&[*w, *h]);
        out.extend_from_slice(&[0; 14]);
    }
    out
}

fn raster(format: Format, width: u32, height: u32) -> Result<Sniffed, ImageError> {
    Ok(Sniffed::Raster {
        format,
        width,
        height,
    })
}

#[test]
fn image_sizes_come_from_the_header() {
    let cases = [
        (png(640, 480), raster(Format::Png, 640, 480)),
        (gif(32, 16), raster(Format::Gif, 32, 16)),
        (jpeg(0xC0, 800, 600), raster(Format::Jpeg, 800, 600)),
        (jpeg(0xC2, 3, 2), raster(Format::Jpeg, 3, 2)),
        (webp_lossy(320, 200), raster(Format::WebP, 320, 200)),
        (webp_lossless(17, 9), raster(Format::WebP, 17, 9)),
        (webp_extended(4000, 3000), raster(Format::WebP, 4000, 3000)),
        (bmp(100, 50), raster(Format::Bmp, 100, 50)),
        (bmp(100, -50), raster(Format::Bmp, 100, 50)),
        (
            ico(&[(16, 16), (0, 0), (48, 48)]),
            raster(Format::Ico, 256, 256),
        ),
    ];
    for (bytes, expected) in cases {
        assert_eq!(image::sniff(&bytes), expected);
    }
}

#[test]
fn an_old_bmp_core_header_is_read() {
    let mut out = b"BM".to_vec();
    out.extend_from_slice(&[0; 12]);
    out.extend_from_slice(&12u32.to_le_bytes());
    out.extend_from_slice(&7u16.to_le_bytes());
    out.extend_from_slice(&5u16.to_le_bytes());
    assert_eq!(image::sniff(&out), raster(Format::Bmp, 7, 5));
}

#[test]
fn a_zero_sized_image_is_refused() {
    for bytes in [png(0, 10), gif(10, 0), jpeg(0xC0, 0, 0), bmp(0, 4)] {
        assert!(
            matches!(image::sniff(&bytes), Err(ImageError::ZeroSize(_))),
            "{:?}",
            image::sniff(&bytes)
        );
    }
    assert!(matches!(
        image::sniff(&ico(&[])),
        Err(ImageError::Malformed(Format::Ico))
    ));
}

#[test]
fn huge_dimensions_are_refused() {
    let side = image::MAX_SIDE;
    assert_eq!(image::sniff(&png(side, 1)), raster(Format::Png, side, 1));
    for bytes in [
        png(side + 1, 1),
        png(1, u32::MAX),
        png(10_001, 10_000),
        webp_extended(1 << 24, 1),
        bmp(i32::MAX, 1),
        bmp(1, i32::MIN),
    ] {
        assert!(
            matches!(image::sniff(&bytes), Err(ImageError::TooLarge { .. })),
            "{:?}",
            image::sniff(&bytes)
        );
    }
    assert_eq!(
        image::sniff(&png(10_000, 10_000)),
        raster(Format::Png, 10_000, 10_000)
    );
}

#[test]
fn a_negative_bmp_width_is_malformed() {
    assert_eq!(
        image::sniff(&bmp(-4, 4)),
        Err(ImageError::Malformed(Format::Bmp))
    );
}

#[test]
fn a_truncated_header_is_reported_for_every_format() {
    let full = [
        (Format::Png, png(1, 1)),
        (Format::Gif, gif(1, 1)),
        (Format::Jpeg, jpeg(0xC0, 1, 1)),
        (Format::WebP, webp_lossy(1, 1)),
        (Format::WebP, webp_lossless(1, 1)),
        (Format::WebP, webp_extended(1, 1)),
        (Format::Bmp, bmp(1, 1)),
        (Format::Ico, ico(&[(1, 1)])),
    ];
    for (format, bytes) in full {
        for cut in 4..bytes.len() {
            let result = image::sniff(&bytes[..cut]);
            // A cut through a JPEG segment or a RIFF header can only be told
            // apart from a broken file by the format.
            assert!(
                matches!(result, Err(ImageError::Truncated(f)) if f == format),
                "{format:?} cut at {cut}: {result:?}"
            );
        }
    }
}

#[test]
fn a_jpeg_without_a_frame_header_is_malformed() {
    let scan_first = [0xFF, 0xD8, 0xFF, 0xDA, 0, 2];
    assert_eq!(
        image::sniff(&scan_first),
        Err(ImageError::Malformed(Format::Jpeg))
    );
    let bad_length = [0xFF, 0xD8, 0xFF, 0xE0, 0, 1];
    assert_eq!(
        image::sniff(&bad_length),
        Err(ImageError::Malformed(Format::Jpeg))
    );
}

#[test]
fn a_png_whose_first_chunk_is_not_ihdr_is_malformed() {
    let mut bytes = png(1, 1);
    bytes[12..16].copy_from_slice(b"IDAT");
    assert_eq!(
        image::sniff(&bytes),
        Err(ImageError::Malformed(Format::Png))
    );
}

#[test]
fn unknown_bytes_are_not_an_image() {
    for bytes in [&b""[..], b"hello", b"\x89PN", b"RIFF\0\0\0\0WAVE"] {
        assert_eq!(image::sniff(bytes), Err(ImageError::Unknown));
    }
}

#[test]
fn svg_is_flagged_and_not_parsed() {
    let svg = b"\xEF\xBB\xBF  <?xml version=\"1.0\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\"><script>x()</script></svg>";
    assert_eq!(image::sniff(svg), Ok(Sniffed::Svg));
    assert_eq!(image::sniff(b"<SVG width='1'/>"), Ok(Sniffed::Svg));
    assert_eq!(Sniffed::Svg.note(), Some("not rendered (scripted format)"));
    assert_eq!(image::sniff(b"<html></html>"), Err(ImageError::Unknown));
}

#[test]
fn image_read_takes_no_more_than_the_header_cap() {
    let mut source = Synthetic {
        len: 10 * 1024 * 1024,
        read: 0,
    };
    let _ = image::read(&mut source).unwrap();
    assert!(source.read <= image::HEADER_CAP as u64);
    let mut bytes = png(2, 3);
    bytes.resize(1024 * 1024, 0);
    assert_eq!(image::read(&bytes[..]).unwrap(), raster(Format::Png, 2, 3));
}

#[test]
fn hostile_image_headers_never_panic() {
    let mut inputs: Vec<Vec<u8>> = vec![
        vec![0xFF, 0xD8, 0xFF],
        vec![0xFF, 0xD8, 0xFF, 0xFF, 0xFF, 0xFF],
        vec![0xFF, 0xD8, 0xFF, 0xC0, 0xFF, 0xFF],
        vec![0xFF, 0xD8, 0xFF, 0xD9],
        vec![0xFF, 0xD8, 0x00, 0x00],
        b"RIFF\xFF\xFF\xFF\xFFWEBPVP8 \xFF\xFF\xFF\xFF".to_vec(),
        b"RIFF\0\0\0\0WEBPABCD".to_vec(),
        ico(&[(0, 0); 2]),
    ];
    let mut huge_count = ico(&[(1, 1)]);
    huge_count[4..6].copy_from_slice(&u16::MAX.to_le_bytes());
    inputs.push(huge_count);
    for input in inputs {
        let _ = image::sniff(&input);
    }
}

// Mode.

#[test]
fn markdown_and_csv_render_rich_by_extension() {
    let d = decide("notes/README.md", 120, b"# Title\n");
    assert_eq!((d.kind, d.mode), (Kind::Markdown, RenderMode::Rich));
    let d = decide("data.csv", 10, b"a,b\n");
    assert_eq!(
        (d.kind, d.mode),
        (Kind::Table { delimiter: None }, RenderMode::Rich)
    );
    let d = decide("DATA.TSV", 10, b"a\tb\n");
    assert_eq!(
        d.kind,
        Kind::Table {
            delimiter: Some(b'\t')
        }
    );
}

#[test]
fn images_are_known_by_their_bytes_not_their_name() {
    let d = decide("photo.txt", 100, &png(4, 4));
    assert_eq!((d.kind, d.mode), (Kind::Image, RenderMode::Rich));
    let d = decide("fake.png", 10, b"not an image at all");
    assert_eq!((d.kind, d.mode), (Kind::Code, RenderMode::Rich));
}

#[test]
fn svg_is_shown_raw_with_a_note() {
    for (path, head) in [
        ("icon.svg", &b"<svg/>"[..]),
        ("icon.xml", b"<svg/>"),
        ("icon.svgz", b"\x1f\x8b\x08\0"),
    ] {
        let d = decide(path, 6, head);
        assert_eq!((d.kind, d.mode), (Kind::Svg, RenderMode::Raw), "{path}");
        assert_eq!(d.note, Some("not rendered (scripted format)"));
    }
}

#[test]
fn a_nul_in_the_first_8_kib_is_binary() {
    let mut head = vec![b'a'; super::SNIFF_LEN];
    head[super::SNIFF_LEN - 1] = 0;
    let d = decide("notes.md", head.len() as u64, &head);
    assert_eq!((d.kind, d.mode), (Kind::Binary, RenderMode::Raw));
    let mut late = vec![b'a'; super::SNIFF_LEN + 1];
    late[super::SNIFF_LEN] = 0;
    assert_eq!(decide("notes.md", 1, &late).kind, Kind::Markdown);
}

#[test]
fn files_past_the_size_cap_are_raw() {
    let d = decide("big.md", super::RICH_CAP + 1, b"# x");
    assert_eq!((d.kind, d.mode), (Kind::Markdown, RenderMode::Raw));
    assert_eq!(d.note, Some("too large to render"));
    assert_eq!(
        decide("big.rs", super::RICH_CAP + 1, b"fn").mode,
        RenderMode::Raw
    );
    assert_eq!(
        decide("big.png", image::FILE_CAP + 1, &png(1, 1)).mode,
        RenderMode::Raw
    );
    assert_eq!(
        decide("ok.md", super::RICH_CAP, b"# x").mode,
        RenderMode::Rich
    );
}

#[test]
fn a_csv_past_the_rich_cap_still_renders_its_first_rows() {
    let d = decide("big.csv", 1 << 30, b"a,b\n");
    assert_eq!(d.mode, RenderMode::Rich);
}

#[test]
fn other_text_is_code_for_the_highlighter() {
    let d = decide("src/main.rs", 10, b"fn main() {}");
    assert_eq!((d.kind, d.mode), (Kind::Code, RenderMode::Rich));
    assert_eq!(decide("Makefile", 0, b"").kind, Kind::Code);
}

// No fetching.

#[test]
fn remote_urls_are_listed_not_fetched() {
    let text = "![a](https://example.com/a.png) see <http://example.org/x>\n\
        [b](./local.md) ![c](data:image/png;base64,AAAA)\n\
        <image href=\"//cdn.example.net/i.png\"/> url('HTTPS://example.com/b.css')\n\
        [d](https://example.com/a.png) ftp://example.com/f";
    assert_eq!(
        remote_urls(text),
        [
            "https://example.com/a.png",
            "http://example.org/x",
            "//cdn.example.net/i.png",
            "HTTPS://example.com/b.css",
            "ftp://example.com/f",
        ]
    );
    assert_eq!(super::NOT_FETCHED, "not fetched");
}

#[test]
fn remote_urls_are_capped() {
    let text: String = (0..super::MAX_REMOTE + 10)
        .map(|i| format!("https://example.com/{i} "))
        .collect();
    assert_eq!(remote_urls(&text).len(), super::MAX_REMOTE);
}

#[test]
fn bare_schemes_are_not_urls() {
    assert!(remote_urls("http:// and https:// and // comment").is_empty());
}

#[test]
fn the_model_has_no_io_beyond_its_reader() {
    let sources = [
        include_str!("mod.rs"),
        include_str!("table.rs"),
        include_str!("csv.rs"),
        include_str!("image.rs"),
    ];
    // Spelled in pieces so this file does not match itself.
    let forbidden = [
        ["std::", "net"].concat(),
        ["std::", "fs"].concat(),
        ["std::", "process"].concat(),
        ["std::", "env"].concat(),
        ["Tcp", "Stream"].concat(),
        ["Udp", "Socket"].concat(),
        ["ure", "q"].concat(),
        ["gp", "ui"].concat(),
        ["File", "::"].concat(),
    ];
    for source in sources {
        for word in &forbidden {
            assert!(!source.contains(word.as_str()), "found {word}");
        }
    }
}

#[test]
fn random_input_never_panics() {
    // A fixed generator, so a failure repeats.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let alphabet = b"|\\`:-\" ,;\t\r\n\0\xFF\xD8\xC0\x89PNGRIFFWEBPVP8LXBMGIF8<svg>/h:te\xC3\xA9";
    let prefixes: [&[u8]; 7] = [
        b"",
        b"\x89PNG\r\n\x1a\n",
        b"\xFF\xD8",
        b"RIFF\0\0\0\0WEBPVP8",
        b"BM",
        b"\0\0\x01\0",
        b"| a | b |\n|---|:-:|\n",
    ];
    for round in 0..4000 {
        let mut bytes = prefixes[round % prefixes.len()].to_vec();
        for _ in 0..next() % 64 {
            bytes.push(alphabet[(next() % alphabet.len() as u64) as usize]);
        }
        let _ = image::sniff(&bytes);
        let _ = decide("f.md", bytes.len() as u64, &bytes);
        let _ = csv::read(&bytes[..], None);
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let _ = table::parse(&lines);
        let _ = remote_urls(&text);
    }
}
