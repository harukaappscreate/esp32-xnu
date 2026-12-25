//! ILI9341 (320x240, SPI2) text console for ESP32-S3 (N16R8).
//!
//! Copyright (c) 2026 haruka_apps. MIT License.
//!
//! Wiring: SCK=GPIO41, MOSI=GPIO42, DC=GPIO2, RESET=GPIO1, CS=GPIO3, LED=3V3.
//! Init sequence reused from harukaappscreate/esp32-x68k (MIT).

use esp_hal::dma::DmaTxBuf;
use esp_hal::gpio::Output;
use esp_hal::spi::master::SpiDma;
use esp_hal::time::{Duration, Instant};
use esp_hal::Blocking;

use crate::font;

pub const W: usize = 320;
pub const H: usize = 240;
pub const BAND: usize = 2;
pub const BAND_BYTES: usize = W * 2 * BAND;

pub const COLS: usize = 40;
pub const ROWS: usize = 18;
const CELL_H: usize = 10;
const TOP_MARGIN: usize = 4;

pub const WAVE_Y0: usize = 188;
pub const WAVE_H: usize = 48;
pub const WAVE_MID: usize = WAVE_Y0 + WAVE_H / 2; // 212
pub const WAVE_AMP: i32 = 20;

pub const BG: u16 = 0x0000;
pub const WHITE: u16 = 0xFFFF;
pub const GREEN: u16 = 0x07E0;
pub const YELLOW: u16 = 0xFFE0;
pub const RED: u16 = 0xF800;
pub const CYAN: u16 = 0x07FF;
pub const GRAY: u16 = 0x8410;

pub struct Console<'d> {
    spi: Option<SpiDma<'d, Blocking>>,
    dc: Output<'d>,
    rst: Output<'d>,
    tx: Option<DmaTxBuf>,
    lines: [[u8; COLS]; ROWS],
    colors: [u16; ROWS],
    row: usize,
    col: usize,
    wave_min: [i8; W],
    wave_max: [i8; W],
    wave_cols: usize,
    wave_color: u16,
}

impl<'d> Console<'d> {
    pub fn new(spi: SpiDma<'d, Blocking>, dc: Output<'d>, rst: Output<'d>, tx: DmaTxBuf) -> Self {
        Self {
            spi: Some(spi),
            dc,
            rst,
            tx: Some(tx),
            lines: [[b' '; COLS]; ROWS],
            colors: [WHITE; ROWS],
            row: 0,
            col: 0,
            wave_min: [0; W],
            wave_max: [0; W],
            wave_cols: 0,
            wave_color: CYAN,
        }
    }

    fn cmd(&mut self, c: u8, data: &[u8]) {
        let spi = self.spi.as_mut().unwrap();
        self.dc.set_low();
        let _ = spi.write(&[c]);
        if !data.is_empty() {
            self.dc.set_high();
            let _ = spi.write(data);
        }
    }

    fn window(&mut self, x0: u16, y0: u16, x1: u16, y1: u16) {
        self.cmd(
            0x2A,
            &[(x0 >> 8) as u8, x0 as u8, (x1 >> 8) as u8, x1 as u8],
        );
        self.cmd(
            0x2B,
            &[(y0 >> 8) as u8, y0 as u8, (y1 >> 8) as u8, y1 as u8],
        );
    }

    fn send_band(&mut self, len: usize) {
        let spi = self.spi.take().unwrap();
        let mut buf = self.tx.take().unwrap();
        buf.set_length(len);
        let xfer = match spi.write_buffer(len, buf) {
            Ok(x) => x,
            Err(_) => panic!("SPI DMA write failed"),
        };
        let (spi_back, buf_back) = xfer.wait();
        self.spi = Some(spi_back);
        self.tx = Some(buf_back);
    }

    #[cold]
    pub fn init(&mut self) {
        let pause = |ms: u64| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(ms) {}
        };
        self.rst.set_high();
        pause(5);
        self.rst.set_low();
        pause(20);
        self.rst.set_high();
        pause(150);
        self.cmd(0x01, &[]); // software reset
        pause(150);
        self.cmd(0xCB, &[0x39, 0x2C, 0x00, 0x34, 0x02]);
        self.cmd(0xCF, &[0x00, 0xC1, 0x30]);
        self.cmd(0xE8, &[0x85, 0x00, 0x78]);
        self.cmd(0xEA, &[0x00, 0x00]);
        self.cmd(0xED, &[0x64, 0x03, 0x12, 0x81]);
        self.cmd(0xF7, &[0x20]);
        self.cmd(0xC0, &[0x23]);
        self.cmd(0xC1, &[0x10]);
        self.cmd(0xC5, &[0x3E, 0x28]);
        self.cmd(0xC7, &[0x86]);
        self.cmd(0x36, &[0x28]); // MADCTL: MV | BGR (landscape 320x240)
        self.cmd(0x3A, &[0x55]); // RGB565
        self.cmd(0xB1, &[0x00, 0x1F]);
        self.cmd(0xB6, &[0x08, 0x82, 0x27]);
        self.cmd(0x11, &[]); // sleep out
        pause(120);
        self.cmd(0x29, &[]); // display on
        pause(20);
        self.clear(BG);
    }

    pub fn clear(&mut self, colour: u16) {
        {
            let buf = self.tx.as_mut().unwrap();
            let hi = (colour >> 8) as u8;
            let lo = colour as u8;
            for px in buf.as_mut_slice()[..BAND_BYTES].chunks_exact_mut(2) {
                px[0] = hi;
                px[1] = lo;
            }
        }
        self.window(0, 0, (W - 1) as u16, (H - 1) as u16);
        self.cmd(0x2C, &[]);
        self.dc.set_high();
        for _ in 0..(H / BAND) {
            self.send_band(BAND_BYTES);
        }
        for line in &mut self.lines {
            line.fill(b' ');
        }
        self.colors.fill(WHITE);
        self.row = 0;
        self.col = 0;
        self.wave_min.fill(0);
        self.wave_max.fill(0);
        self.wave_cols = 0;
        self.wave_color = CYAN;
        self.draw_wave_band();
    }

    #[inline]
    pub fn render_scanline(&self, y: usize, out: &mut [u16; W]) {
        if y >= WAVE_Y0 && y < WAVE_Y0 + WAVE_H {
            out.fill(BG);
            if y == WAVE_Y0 || y == WAVE_Y0 + WAVE_H - 1 {
                out.fill(GRAY);
                return;
            }
            out[0] = GRAY;
            out[W - 1] = GRAY;
            let dy = (y as i32) - (WAVE_MID as i32);
            if y == WAVE_MID {
                for x in 1..(W - 1) {
                    out[x] = GRAY;
                }
            }
            let drawn = self.wave_cols.min(W - 2);
            for x in 1..=drawn {
                let lo = self.wave_min[x] as i32;
                let hi = self.wave_max[x] as i32;
                if dy >= lo && dy <= hi {
                    out[x] = self.wave_color;
                }
            }
            return;
        }
        if y < TOP_MARGIN || y >= TOP_MARGIN + ROWS * CELL_H {
            out.fill(BG);
            return;
        }
        let rel = y - TOP_MARGIN;
        let row = rel / CELL_H;
        let sub = rel % CELL_H;
        if sub >= 8 {
            out.fill(BG);
            return;
        }
        let fg = self.colors[row];
        for col in 0..COLS {
            let bits = font::glyph(self.lines[row][col])[sub];
            let base = col * 8;
            for bit in 0..8 {
                out[base + bit] = if (bits & (0x80 >> bit)) != 0 { fg } else { BG };
            }
        }
    }

    pub fn draw_wave_band(&mut self) {
        let y0 = WAVE_Y0 as u16;
        let y1 = (WAVE_Y0 + WAVE_H - 1) as u16;
        let mut scan_a = [BG; W];
        let mut scan_b = [BG; W];
        self.window(0, y0, (W - 1) as u16, y1);
        self.cmd(0x2C, &[]);
        self.dc.set_high();
        for band in 0..(WAVE_H / BAND) {
            let line_a = WAVE_Y0 + band * BAND;
            let line_b = line_a + 1;
            self.render_scanline(line_a, &mut scan_a);
            self.render_scanline(line_b, &mut scan_b);
            {
                let dst = &mut self.tx.as_mut().unwrap().as_mut_slice()[..BAND_BYTES];
                for (si, row_px) in [&scan_a, &scan_b].iter().enumerate() {
                    let row_off = si * W * 2;
                    for (x, &c) in row_px.iter().enumerate() {
                        let o = row_off + x * 2;
                        dst[o] = (c >> 8) as u8;
                        dst[o + 1] = c as u8;
                    }
                }
            }
            self.send_band(BAND_BYTES);
        }
    }

    pub fn wave_reset(&mut self, color: u16) {
        self.wave_min.fill(0);
        self.wave_max.fill(0);
        self.wave_cols = 0;
        self.wave_color = color;
        self.draw_wave_band();
    }

    #[inline]
    pub fn wave_set_col(&mut self, x: usize, min_px: i8, max_px: i8) {
        if x >= 1 && x < W - 1 {
            let lo = min_px.clamp(-(WAVE_AMP as i8), WAVE_AMP as i8);
            let hi = max_px.clamp(-(WAVE_AMP as i8), WAVE_AMP as i8);
            self.wave_min[x] = lo.min(hi);
            self.wave_max[x] = lo.max(hi);
            if x > self.wave_cols {
                self.wave_cols = x;
            }
        }
    }

    pub fn wave_finish(&mut self, color: u16) {
        self.wave_color = color;
        self.draw_wave_band();
    }

    fn draw_row(&mut self, row: usize) {
        let y0 = (TOP_MARGIN + row * CELL_H) as u16;
        let y1 = y0 + CELL_H as u16 - 1;
        let mut scan = [BG; W];

        self.window(0, y0, (W - 1) as u16, y1);
        self.cmd(0x2C, &[]);
        self.dc.set_high();

        for band in 0..(CELL_H / BAND) {
            let line_a = (y0 as usize) + band * BAND;
            let line_b = line_a + 1;
            let mut scan_b = [BG; W];
            self.render_scanline(line_a, &mut scan);
            self.render_scanline(line_b, &mut scan_b);
            {
                let dst = &mut self.tx.as_mut().unwrap().as_mut_slice()[..BAND_BYTES];
                for (si, row_px) in [&scan, &scan_b].iter().enumerate() {
                    let row_off = si * W * 2;
                    for (x, &c) in row_px.iter().enumerate() {
                        let o = row_off + x * 2;
                        dst[o] = (c >> 8) as u8;
                        dst[o + 1] = c as u8;
                    }
                }
            }
            self.send_band(BAND_BYTES);
        }
    }

    /// Stream exact rendered 320x240 RGB565 pixels over serial as Base64-encoded PAL8_RLE1
    /// with an FNV-1a 32-bit checksum over all 76,800 decoded LE RGB565 pixels.
    pub fn dump_rle_serial(&self, mut write_fn: impl FnMut(&[u8])) {
        const PALETTE: [u16; 8] = [
            BG, WHITE, GREEN, YELLOW, RED, CYAN, 0x001F, 0x8410,
        ];
        const B64: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

        let pal_idx = |c: u16| -> u8 {
            for (i, &p) in PALETTE.iter().enumerate() {
                if p == c {
                    return i as u8;
                }
            }
            1 // fallback: WHITE
        };

        write_fn(
            b"\r\n--- ESP32XNU_LCD_BEGIN 320 240 PAL8_RLE1 0000,FFFF,07E0,FFE0,F800,07FF,001F,8410 ---\r\n",
        );

        let mut b64_in = [0u8; 57]; // 57 raw bytes -> 76 base64 chars
        let mut b64_len = 0usize;
        let mut b64_out = [0u8; 78]; // 76 chars + "\r\n"

        let mut flush_b64 = |raw: &[u8], out_fn: &mut dyn FnMut(&[u8])| {
            let mut o = 0usize;
            let mut i = 0usize;
            while i < raw.len() {
                let b0 = raw[i] as u32;
                let has1 = i + 1 < raw.len();
                let has2 = i + 2 < raw.len();
                let b1 = if has1 { raw[i + 1] as u32 } else { 0 };
                let b2 = if has2 { raw[i + 2] as u32 } else { 0 };
                let v = (b0 << 16) | (b1 << 8) | b2;
                b64_out[o] = B64[((v >> 18) & 0x3F) as usize];
                b64_out[o + 1] = B64[((v >> 12) & 0x3F) as usize];
                b64_out[o + 2] = if has1 { B64[((v >> 6) & 0x3F) as usize] } else { b'=' };
                b64_out[o + 3] = if has2 { B64[(v & 0x3F) as usize] } else { b'=' };
                o += 4;
                i += 3;
            }
            b64_out[o] = b'\r';
            b64_out[o + 1] = b'\n';
            out_fn(&b64_out[..o + 2]);
        };

        let mut push_byte = |b: u8, out_fn: &mut dyn FnMut(&[u8])| {
            b64_in[b64_len] = b;
            b64_len += 1;
            if b64_len == b64_in.len() {
                flush_b64(&b64_in[..b64_len], out_fn);
                b64_len = 0;
            }
        };

        let mut emit_run = |idx: u8, mut count: u32, out_fn: &mut dyn FnMut(&[u8])| {
            while count > 0 {
                if count <= 31 {
                    push_byte((idx << 5) | (count as u8), out_fn);
                    count = 0;
                } else {
                    let chunk = count.min(65535);
                    push_byte(idx << 5, out_fn);
                    push_byte((chunk & 0xFF) as u8, out_fn);
                    push_byte(((chunk >> 8) & 0xFF) as u8, out_fn);
                    count -= chunk;
                }
            }
        };

        let mut scan = [BG; W];
        let mut fnv: u32 = 0x811C_9DC5;
        let mut run_idx: u8 = 0;
        let mut run_len: u32 = 0;

        for y in 0..H {
            self.render_scanline(y, &mut scan);
            for &px in &scan {
                let le = px.to_le_bytes();
                fnv ^= le[0] as u32;
                fnv = fnv.wrapping_mul(0x0100_0193);
                fnv ^= le[1] as u32;
                fnv = fnv.wrapping_mul(0x0100_0193);

                let idx = pal_idx(px);
                if run_len == 0 {
                    run_idx = idx;
                    run_len = 1;
                } else if idx == run_idx {
                    run_len += 1;
                } else {
                    emit_run(run_idx, run_len, &mut write_fn);
                    run_idx = idx;
                    run_len = 1;
                }
            }
        }
        if run_len > 0 {
            emit_run(run_idx, run_len, &mut write_fn);
        }
        if b64_len > 0 {
            flush_b64(&b64_in[..b64_len], &mut write_fn);
        }

        // Format footer without heap allocation.
        let mut footer = *b"--- ESP32XNU_LCD_END pixels=76800 fnv32=0x00000000 ---\r\n";
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for i in 0..8 {
            let nibble = ((fnv >> (28 - i * 4)) & 0xF) as usize;
            footer[42 + i] = HEX[nibble];
        }
        write_fn(&footer);
    }

    /// Overwrite an existing row in-place and redraw only that row band (no scrolling).
    pub fn set_line(&mut self, row: usize, color: u16, text: &str) {
        if row >= ROWS {
            return;
        }
        self.lines[row].fill(b' ');
        let bytes = text.as_bytes();
        let n = bytes.len().min(COLS);
        self.lines[row][..n].copy_from_slice(&bytes[..n]);
        self.colors[row] = color;
        self.draw_row(row);
    }

    /// Print a line and return its row index for subsequent in-place updates.
    pub fn reserve_line(&mut self, color: u16, text: &str) -> usize {
        self.print_line(color, text);
        self.row.saturating_sub(1)
    }

    fn scroll_up(&mut self, redraw_bottom: bool) {
        for r in 0..(ROWS - 1) {
            self.lines[r] = self.lines[r + 1];
            self.colors[r] = self.colors[r + 1];
        }
        self.lines[ROWS - 1].fill(b' ');
        self.colors[ROWS - 1] = WHITE;
        self.row = ROWS - 1;
        self.col = 0;
        let limit = if redraw_bottom { ROWS } else { ROWS - 1 };
        for r in 0..limit {
            self.draw_row(r);
        }
    }

    pub fn print_line(&mut self, color: u16, text: &str) {
        if self.row >= ROWS {
            self.scroll_up(false);
        }
        let r = self.row;
        self.lines[r].fill(b' ');
        let bytes = text.as_bytes();
        let n = bytes.len().min(COLS);
        self.lines[r][..n].copy_from_slice(&bytes[..n]);
        self.colors[r] = color;
        self.draw_row(r);
        self.row += 1;
        self.col = 0;
    }

    /// Append raw terminal bytes at the current cursor, scrolling upward when full.
    pub fn put_bytes(&mut self, color: u16, bytes: &[u8]) {
        let mut dirty_mask: u32 = 0;
        for &ch in bytes {
            if self.row >= ROWS {
                self.scroll_up(true);
                dirty_mask = 0;
            }
            match ch {
                b'\r' => {
                    self.col = 0;
                }
                b'\n' => {
                    self.col = 0;
                    self.row += 1;
                    if self.row >= ROWS {
                        self.scroll_up(true);
                        dirty_mask = 0;
                    }
                }
                0x08 | 0x7F => {
                    if self.col > 0 {
                        self.col -= 1;
                        self.lines[self.row][self.col] = b' ';
                        dirty_mask |= 1u32 << self.row;
                    }
                }
                0x20..=0x7E => {
                    if self.col >= COLS {
                        self.col = 0;
                        self.row += 1;
                        if self.row >= ROWS {
                            self.scroll_up(true);
                            dirty_mask = 0;
                        }
                    }
                    self.lines[self.row][self.col] = ch;
                    self.colors[self.row] = color;
                    self.col += 1;
                    dirty_mask |= 1u32 << self.row;
                }
                _ => {}
            }
        }
        if dirty_mask != 0 {
            for r in 0..ROWS {
                if (dirty_mask & (1u32 << r)) != 0 {
                    self.draw_row(r);
                }
            }
        }
    }

    #[allow(dead_code)]
    pub fn put_char(&mut self, color: u16, ch: u8) {
        self.put_bytes(color, &[ch]);
    }

    pub fn print_wrapped(&mut self, color: u16, text: &str) {
        let bytes = text.as_bytes();
        if bytes.is_empty() {
            self.print_line(color, "");
            return;
        }
        let mut pos = 0usize;
        while pos < bytes.len() {
            let end = (pos + COLS).min(bytes.len());
            let slice = core::str::from_utf8(&bytes[pos..end]).unwrap_or("?");
            self.print_line(color, slice);
            pos = end;
        }
    }
}
