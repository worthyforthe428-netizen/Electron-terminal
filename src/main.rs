use std::io::{Read, Write};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use eframe::egui::{
    self, text::LayoutJob, Color32, FontId, Key, Modifiers, Rect, Sense, TextFormat, Vec2,
};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};

const FONT_SIZE: f32 = 15.0;
const BG: Color32 = Color32::from_rgb(0x10, 0x12, 0x1a);
const FG: Color32 = Color32::from_rgb(0xd8, 0xde, 0xe9);
const SCROLLBACK: usize = 5000;

const BANNER: &str = concat!(
    "\x1b[1;36m",
    " _____ _           _                   \r\n",
    "| ____| | ___  ___| |_ _ __ ___  _ __  \r\n",
    "|  _| | |/ _ \\/ __| __| '__/ _ \\| '_ \\ \r\n",
    "| |___| |  __/ (__| |_| | | (_) | | | |\r\n",
    "|_____|_|\\___|\\___|\\__|_|  \\___/|_| |_|\r\n",
    "\x1b[0;2m        a terminal powered by fish\x1b[0m\r\n\r\n",
);

/// Standard xterm 16-colour palette.
const PALETTE: [Color32; 16] = [
    Color32::from_rgb(0x1d, 0x20, 0x2b),
    Color32::from_rgb(0xe0, 0x6c, 0x75),
    Color32::from_rgb(0x98, 0xc3, 0x79),
    Color32::from_rgb(0xe5, 0xc0, 0x7b),
    Color32::from_rgb(0x61, 0xaf, 0xef),
    Color32::from_rgb(0xc6, 0x78, 0xdd),
    Color32::from_rgb(0x56, 0xb6, 0xc2),
    Color32::from_rgb(0xab, 0xb2, 0xbf),
    Color32::from_rgb(0x5c, 0x63, 0x70),
    Color32::from_rgb(0xff, 0x7b, 0x86),
    Color32::from_rgb(0xb5, 0xe8, 0x90),
    Color32::from_rgb(0xff, 0xd8, 0x8a),
    Color32::from_rgb(0x7c, 0xc4, 0xff),
    Color32::from_rgb(0xe0, 0x95, 0xf5),
    Color32::from_rgb(0x70, 0xd6, 0xe2),
    Color32::from_rgb(0xff, 0xff, 0xff),
];

fn to_color(c: vt100::Color, default: Color32) -> Color32 {
    match c {
        vt100::Color::Default => default,
        vt100::Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
        vt100::Color::Idx(i) => {
            let i = i as usize;
            if i < 16 {
                PALETTE[i]
            } else if i < 232 {
                // 6x6x6 colour cube
                let i = i - 16;
                let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
                Color32::from_rgb(level(i / 36), level((i / 6) % 6), level(i % 6))
            } else {
                let v = (8 + (i - 232) * 10) as u8;
                Color32::from_rgb(v, v, v)
            }
        }
    }
}

/// Answers the terminal queries programs send (fish waits for these before accepting input).
#[derive(Default)]
struct Replies(Vec<u8>);

impl vt100::Callbacks for Replies {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        _i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (i1, c) {
            // Primary device attributes: "VT220 with ANSI colour".
            (None, 'c') => self.0.extend_from_slice(b"\x1b[?62;22c"),
            // Secondary device attributes.
            (Some(b'>'), 'c') => self.0.extend_from_slice(b"\x1b[>1;10;0c"),
            // XTVERSION
            (Some(b'>'), 'q') => self.0.extend_from_slice(b"\x1bP>|Electron 0.1\x1b\\"),
            // Device status report / cursor position report.
            (None, 'n') if first == 5 => self.0.extend_from_slice(b"\x1b[0n"),
            (None, 'n') if first == 6 => {
                let (r, c) = screen.cursor_position();
                self.0.extend_from_slice(format!("\x1b[{};{}R", r + 1, c + 1).as_bytes());
            }
            _ => {}
        }
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        // Foreground / background colour queries.
        if params.len() == 2 && params[1] == b"?" {
            let (code, col) = match params[0] {
                b"10" => ("10", FG),
                b"11" => ("11", BG),
                _ => return,
            };
            let reply = format!(
                "\x1b]{code};rgb:{0:02x}{0:02x}/{1:02x}{1:02x}/{2:02x}{2:02x}\x1b\\",
                col.r(),
                col.g(),
                col.b()
            );
            self.0.extend_from_slice(reply.as_bytes());
        }
    }
}

struct Electron {
    parser: vt100::Parser<Replies>,
    rx: Receiver<Vec<u8>>,
    writer: Box<dyn Write + Send>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    size: (u16, u16), // (rows, cols)
    scroll: usize,
}

impl Electron {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (rows, cols) = (30u16, 100u16);
        let pty = native_pty_system()
            .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .expect("failed to open pty");

        let mut cmd = CommandBuilder::new("fish");
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "Electron");
        if let Ok(dir) = std::env::current_dir() {
            cmd.cwd(dir);
        }
        let child = pty.slave.spawn_command(cmd).expect("failed to start fish");
        drop(pty.slave);

        let mut reader = pty.master.try_clone_reader().expect("pty reader");
        let writer = pty.master.take_writer().expect("pty writer");

        let (tx, rx) = mpsc::channel();
        let ctx = cc.egui_ctx.clone();
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                        ctx.request_repaint();
                    }
                }
            }
            ctx.request_repaint();
        });

        let mut parser = vt100::Parser::new_with_callbacks(nz(rows), nz(cols), SCROLLBACK, Replies::default());
        parser.process(BANNER.as_bytes());

        Self {
            parser,
            rx,
            writer,
            master: pty.master,
            child,
            size: (rows, cols),
            scroll: 0,
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        let _ = self.writer.write_all(bytes);
        let _ = self.writer.flush();
        self.scroll = 0;
    }

    fn handle_input(&mut self, ctx: &egui::Context) {
        let events = ctx.input(|i| i.events.clone());
        let app_cursor = self.parser.screen().application_cursor();
        for ev in events {
            match ev {
                egui::Event::Text(t) => self.send(t.as_bytes()),
                egui::Event::Paste(t) => {
                    if self.parser.screen().bracketed_paste() {
                        self.send(b"\x1b[200~");
                        self.send(t.as_bytes());
                        self.send(b"\x1b[201~");
                    } else {
                        self.send(t.as_bytes());
                    }
                }
                // egui turns Ctrl+C / Ctrl+X into clipboard events; give them to the shell.
                egui::Event::Copy => self.send(&[0x03]),
                egui::Event::Cut => self.send(&[0x18]),
                egui::Event::MouseWheel { delta, .. } => {
                    let max = SCROLLBACK;
                    if delta.y > 0.0 {
                        self.scroll = (self.scroll + 3).min(max);
                    } else if delta.y < 0.0 {
                        self.scroll = self.scroll.saturating_sub(3);
                    }
                }
                egui::Event::Key { key, pressed: true, modifiers, .. } => {
                    if let Some(bytes) = key_bytes(key, modifiers, app_cursor) {
                        self.send(&bytes);
                    }
                }
                _ => {}
            }
        }
    }
}

fn nz(v: u16) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(v.max(1)).unwrap()
}

fn key_bytes(key: Key, m: Modifiers, app_cursor: bool) -> Option<Vec<u8>> {
    let arrow = |c: u8| -> Vec<u8> {
        if m.ctrl {
            vec![0x1b, b'[', b'1', b';', b'5', c]
        } else if m.alt {
            vec![0x1b, b'[', b'1', b';', b'3', c]
        } else if app_cursor {
            vec![0x1b, b'O', c]
        } else {
            vec![0x1b, b'[', c]
        }
    };
    // Ctrl+letter → control character.
    if m.ctrl && !m.alt {
        let name = key.name();
        if name.len() == 1 {
            let c = name.as_bytes()[0].to_ascii_lowercase();
            if c.is_ascii_lowercase() {
                return Some(vec![c - b'a' + 1]);
            }
        }
    }
    // Alt+letter → ESC prefix (egui doesn't emit Text for these).
    if m.alt && !m.ctrl {
        let name = key.name();
        if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() {
            let c = name.as_bytes()[0].to_ascii_lowercase();
            return Some(vec![0x1b, c]);
        }
    }
    Some(match key {
        Key::Enter => vec![b'\r'],
        Key::Backspace => {
            if m.ctrl || m.alt { vec![0x1b, 0x7f] } else { vec![0x7f] }
        }
        Key::Tab => if m.shift { b"\x1b[Z".to_vec() } else { vec![b'\t'] },
        Key::Escape => vec![0x1b],
        Key::ArrowUp => arrow(b'A'),
        Key::ArrowDown => arrow(b'B'),
        Key::ArrowRight => arrow(b'C'),
        Key::ArrowLeft => arrow(b'D'),
        Key::Home => arrow(b'H'),
        Key::End => arrow(b'F'),
        Key::Delete => b"\x1b[3~".to_vec(),
        Key::Insert => b"\x1b[2~".to_vec(),
        Key::PageUp => b"\x1b[5~".to_vec(),
        Key::PageDown => b"\x1b[6~".to_vec(),
        Key::F1 => b"\x1bOP".to_vec(),
        Key::F2 => b"\x1bOQ".to_vec(),
        Key::F3 => b"\x1bOR".to_vec(),
        Key::F4 => b"\x1bOS".to_vec(),
        _ => return None,
    })
}

impl eframe::App for Electron {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        // Pull everything fish has written.
        while let Ok(bytes) = self.rx.try_recv() {
            self.parser.process(&bytes);
        }
        let replies = std::mem::take(&mut self.parser.callbacks_mut().0);
        if !replies.is_empty() {
            let _ = self.writer.write_all(&replies);
            let _ = self.writer.flush();
        }
        // Close the window when fish exits.
        if let Ok(Some(_)) = self.child.try_wait() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        self.handle_input(ctx);

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG).inner_margin(8.0))
            .show(ui, |ui| {
                let font = FontId::monospace(FONT_SIZE);
                let (cw, ch) = ui.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));

                // Resize the pty to fit the window.
                let avail = ui.available_size();
                let cols = ((avail.x / cw).floor() as u16).max(10);
                let rows = ((avail.y / ch).floor() as u16).max(3);
                if (rows, cols) != self.size {
                    self.size = (rows, cols);
                    self.parser.set_size(nz(rows), nz(cols));
                    let _ = self.master.resize(PtySize {
                        rows,
                        cols,
                        pixel_width: avail.x as u16,
                        pixel_height: avail.y as u16,
                    });
                }

                self.parser.screen_mut().set_scrollback(self.scroll);
                self.scroll = self.parser.screen().scrollback();

                let (rect, _) = ui.allocate_exact_size(avail, Sense::click());
                let painter = ui.painter_at(rect);
                let screen = self.parser.screen();

                for row in 0..rows {
                    let y = rect.top() + row as f32 * ch;
                    let mut job = LayoutJob::default();
                    for col in 0..cols {
                        let Some(cell) = screen.cell(row, col) else { continue };
                        if cell.is_wide_continuation() {
                            continue;
                        }
                        let mut fg = to_color(cell.fgcolor(), FG);
                        let mut bg = to_color(cell.bgcolor(), BG);
                        if cell.bold() {
                            if let vt100::Color::Idx(i @ 0..=7) = cell.fgcolor() {
                                fg = PALETTE[i as usize + 8];
                            }
                        }
                        if cell.inverse() {
                            std::mem::swap(&mut fg, &mut bg);
                        }
                        if cell.dim() {
                            fg = fg.gamma_multiply(0.6);
                        }
                        if bg != BG {
                            let x = rect.left() + col as f32 * cw;
                            let w = if cell.is_wide() { 2.0 * cw } else { cw };
                            painter.rect_filled(
                                Rect::from_min_size(egui::pos2(x, y), Vec2::new(w, ch)),
                                0.0,
                                bg,
                            );
                        }
                        let contents = cell.contents();
                        let text = if contents.is_empty() { " " } else { contents };
                        job.append(
                            text,
                            0.0,
                            TextFormat {
                                font_id: font.clone(),
                                color: fg,
                                italics: cell.italic(),
                                underline: if cell.underline() {
                                    egui::Stroke::new(1.0, fg)
                                } else {
                                    egui::Stroke::NONE
                                },
                                ..Default::default()
                            },
                        );
                    }
                    let galley = ui.fonts_mut(|f| f.layout_job(job));
                    painter.galley(egui::pos2(rect.left(), y), galley, FG);
                }

                // Cursor
                if self.scroll == 0 && !screen.hide_cursor() {
                    let (cr, cc) = screen.cursor_position();
                    let pos = egui::pos2(rect.left() + cc as f32 * cw, rect.top() + cr as f32 * ch);
                    let r = Rect::from_min_size(pos, Vec2::new(cw, ch));
                    if ctx.input(|i| i.focused) {
                        painter.rect_filled(r, 1.0, Color32::from_rgba_unmultiplied(0x56, 0xb6, 0xc2, 150));
                    } else {
                        painter.rect_stroke(r, 1.0, egui::Stroke::new(1.0, PALETTE[6]), egui::StrokeKind::Inside);
                    }
                }
            });
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Electron")
            .with_app_id("electron-terminal")
            .with_inner_size([960.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native("Electron", options, Box::new(|cc| Ok(Box::new(Electron::new(cc)))))
}
