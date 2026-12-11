//! Zero-dependency OpenGL 2D Holographic Command, Talk & Job Dispatch HUD
//! with built-in crisp 5x7 pixel-vector ASCII font (0 external font crates, ~1 KB static ROM).

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HudMode {
    Chat,
    Job,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HudClickAction {
    None,
    SelectChat,
    SelectJob,
    CycleToy,
    Approve,
    Close,
    FocusInput,
}

pub struct HudState {
    pub open: bool,
    pub mode: HudMode,
    pub input: String,
    pub status: String,
    pub reply: String,
    pub pending_approvals: u32,
    pub verts: Vec<f32>,
    pub panel_rect: [f32; 4],
    // Cached button rects (x, y, w, h) in logical window pixels for instant click hit-testing
    btn_chat: [f32; 4],
    btn_job: [f32; 4],
    btn_toy: [f32; 4],
    btn_approve: [f32; 4],
    btn_close: [f32; 4],
    input_rect: [f32; 4],
}

impl HudState {
    pub fn new() -> Self {
        Self {
            open: false,
            mode: HudMode::Chat,
            input: String::new(),
            status: "CLICK MOUSE TO TALK OR GIVE JOBS".into(),
            reply: "Hi! Ask me anything or switch to JOB to launch a background task.".into(),
            pending_approvals: 0,
            verts: Vec::with_capacity(8192),
            panel_rect: [0.0; 4],
            btn_chat: [0.0; 4],
            btn_job: [0.0; 4],
            btn_toy: [0.0; 4],
            btn_approve: [0.0; 4],
            btn_close: [0.0; 4],
            input_rect: [0.0; 4],
        }
    }

    pub fn hit_test(&self, x: f32, y: f32) -> HudClickAction {
        if !self.open {
            return HudClickAction::None;
        }
        let in_r = |r: [f32; 4]| x >= r[0] && x <= r[0] + r[2] && y >= r[1] && y <= r[1] + r[3];
        if in_r(self.btn_close) {
            HudClickAction::Close
        } else if self.pending_approvals > 0 && in_r(self.btn_approve) {
            HudClickAction::Approve
        } else if in_r(self.btn_chat) {
            HudClickAction::SelectChat
        } else if in_r(self.btn_job) {
            HudClickAction::SelectJob
        } else if in_r(self.btn_toy) {
            HudClickAction::CycleToy
        } else if in_r(self.input_rect) {
            HudClickAction::FocusInput
        } else {
            HudClickAction::None
        }
    }

    /// Push a crisp glowing diamond/pixel sparkle quad in desktop screen coordinates (for free-roam trails!).
    pub fn push_trail_spark(&mut self, cx: f32, cy: f32, r: f32, c: [f32; 4]) {
        // Outer soft halo
        let hr = r * 2.1;
        self.push_rect(cx - hr, cy - hr, hr * 2.0, hr * 2.0, [c[0], c[1], c[2], c[3] * 0.28]);
        // Bright core
        self.push_rect(cx - r, cy - r, r * 2.0, r * 2.0, c);
    }

    /// Build 2D HUD triangles anchored anywhere on a full-desktop overlay (or compact window).
    /// Note: does NOT clear `self.verts` if caller pre-pushed desktop trail sparks — call `self.verts.clear()` first!
    #[allow(clippy::too_many_arguments)]
    pub fn build_anchored(
        &mut self,
        screen_w: f32,
        screen_h: f32,
        mouse_cx: f32,
        mouse_cy: f32,
        mouse_half_h: f32,
        t: f32,
        hovered: bool,
        live_label: &str,
    ) {
        if !self.open {
            self.panel_rect = [0.0; 4];
            // 100% chrome-free while free-roaming! Only show a tiny floating pill on hover or urgent approval.
            if hovered || self.pending_approvals > 0 {
                let text = if self.pending_approvals > 0 {
                    format!("APPROVAL ({}) - CLICK", self.pending_approvals)
                } else if !live_label.is_empty() {
                    live_label.to_ascii_uppercase()
                } else {
                    "CLICK TO TALK / JOB".into()
                };
                let scale = 1.4_f32;
                let max_chars = 28usize;
                let shown: String = text.chars().take(max_chars).collect();
                let tw = shown.len() as f32 * 6.0 * scale;
                let pw = (tw + 18.0).min(screen_w - 16.0);
                let ph = 20.0;
                let px = (mouse_cx - pw * 0.5).clamp(8.0, (screen_w - pw - 8.0).max(8.0));
                let mut py = mouse_cy + mouse_half_h + 6.0;
                if py + ph + 8.0 > screen_h {
                    py = (mouse_cy - mouse_half_h - ph - 8.0).max(8.0);
                }
                let border = if self.pending_approvals > 0 {
                    [1.0, 0.36, 0.32, 0.92]
                } else {
                    [0.24, 0.94, 1.0, 0.62]
                };
                self.push_box(px, py, pw, ph, [0.04, 0.06, 0.10, 0.80], border);
                self.push_text(px + 9.0, py + 5.0, scale, &shown, [0.88, 0.96, 1.0, 0.96]);
            }
            return;
        }

        // Expanded Obsidian Glass Command & Talk Panel floating cleanly right next to the mouse!
        let panel_w = 340.0_f32.min((screen_w - 16.0).max(220.0));
        let panel_h = 142.0_f32;
        let panel_x = (mouse_cx - panel_w * 0.5).clamp(10.0, (screen_w - panel_w - 10.0).max(10.0));
        let below_y = mouse_cy + mouse_half_h + 10.0;
        let panel_y = if below_y + panel_h + 10.0 <= screen_h {
            below_y
        } else {
            (mouse_cy - mouse_half_h - panel_h - 10.0).max(10.0)
        };
        self.panel_rect = [panel_x, panel_y, panel_w, panel_h];

        let border_col = if self.pending_approvals > 0 {
            [1.0, 0.38, 0.34, 0.95]
        } else if self.mode == HudMode::Job {
            [1.0, 0.78, 0.26, 0.88]
        } else {
            [0.26, 0.95, 1.0, 0.88]
        };

        self.push_box(panel_x, panel_y, panel_w, panel_h, [0.04, 0.06, 0.10, 0.92], border_col);

        // Top pill row: [CHAT] [JOB] [TOY] [APPROVE?] ... [X]
        let pill_y = panel_y + 7.0;
        let pill_h = 20.0;
        let mut cx = panel_x + 8.0;

        let chat_active = self.mode == HudMode::Chat;
        self.btn_chat = [cx, pill_y, 50.0, pill_h];
        self.push_box(
            cx, pill_y, 50.0, pill_h,
            if chat_active { [0.10, 0.34, 0.42, 0.95] } else { [0.08, 0.11, 0.16, 0.85] },
            if chat_active { [0.32, 0.96, 1.0, 1.0] } else { [0.24, 0.52, 0.62, 0.5] },
        );
        self.push_text(cx + 9.0, pill_y + 5.0, 1.5, "CHAT", [0.92, 0.99, 1.0, 1.0]);
        cx += 56.0;

        let job_active = self.mode == HudMode::Job;
        self.btn_job = [cx, pill_y, 44.0, pill_h];
        self.push_box(
            cx, pill_y, 44.0, pill_h,
            if job_active { [0.38, 0.28, 0.08, 0.95] } else { [0.08, 0.11, 0.16, 0.85] },
            if job_active { [1.0, 0.80, 0.28, 1.0] } else { [0.52, 0.44, 0.24, 0.5] },
        );
        self.push_text(cx + 9.0, pill_y + 5.0, 1.5, "JOB", [1.0, 0.94, 0.78, 1.0]);
        cx += 50.0;

        self.btn_toy = [cx, pill_y, 44.0, pill_h];
        self.push_box(cx, pill_y, 44.0, pill_h, [0.18, 0.11, 0.28, 0.88], [0.78, 0.48, 1.0, 0.8]);
        self.push_text(cx + 9.0, pill_y + 5.0, 1.5, "TOY", [0.95, 0.86, 1.0, 1.0]);
        cx += 50.0;

        if self.pending_approvals > 0 {
            let pulse = 0.65 + 0.35 * (t * 8.0).sin().abs();
            self.btn_approve = [cx, pill_y, 68.0, pill_h];
            self.push_box(cx, pill_y, 68.0, pill_h, [0.48, 0.12, 0.12, 0.95], [1.0, 0.42, 0.36, pulse]);
            self.push_text(cx + 6.0, pill_y + 5.0, 1.4, "APPROVE", [1.0, 0.92, 0.90, 1.0]);
        } else {
            self.btn_approve = [0.0; 4];
        }

        // Close button [X] top-right
        let close_x = panel_x + panel_w - 28.0;
        self.btn_close = [close_x, pill_y, 20.0, pill_h];
        self.push_box(close_x, pill_y, 20.0, pill_h, [0.14, 0.16, 0.22, 0.88], [0.65, 0.75, 0.86, 0.55]);
        self.push_text(close_x + 6.0, pill_y + 5.0, 1.5, "X", [0.92, 0.95, 1.0, 0.95]);

        // Status subtitle line
        let st_y = pill_y + pill_h + 6.0;
        let st_text = if !self.status.is_empty() {
            self.status.to_ascii_uppercase()
        } else {
            live_label.to_ascii_uppercase()
        };
        let max_st = ((panel_w - 18.0) / 8.0).floor().max(8.0) as usize;
        let st_trunc: String = st_text.chars().take(max_st).collect();
        self.push_text(panel_x + 9.0, st_y, 1.3, &st_trunc, [0.46, 0.92, 1.0, 0.88]);

        // Speech Bubble Reply Area (word-wrapped up to 4 lines!)
        let rep_y = st_y + 14.0;
        let scale = 1.5_f32;
        let cols = ((panel_w - 20.0) / (6.0 * scale)).floor().max(12.0) as usize;
        let lines = wrap_lines(&self.reply, cols, 4);
        for (i, ln) in lines.iter().enumerate() {
            self.push_text(panel_x + 10.0, rep_y + i as f32 * 14.0, scale, ln, [0.90, 0.95, 1.0, 0.95]);
        }

        // Input Box at bottom of panel
        let in_h = 26.0;
        let in_y = panel_y + panel_h - in_h - 8.0;
        let in_x = panel_x + 8.0;
        let in_w = panel_w - 16.0;
        self.input_rect = [in_x, in_y, in_w, in_h];
        self.push_box(in_x, in_y, in_w, in_h, [0.02, 0.04, 0.07, 0.96], border_col);

        let prefix = if self.mode == HudMode::Job { "JOB> " } else { "> " };
        let max_in_chars = ((in_w - 16.0) / (6.0 * scale)).floor().max(8.0) as usize;
        let avail = max_in_chars.saturating_sub(prefix.len() + 1);
        let disp_in: String = if self.input.is_empty() {
            (if self.mode == HudMode::Job { "TYPE JOB & ENTER..." } else { "TYPE TO TALK & ENTER..." }).into()
        } else {
            let start = self.input.len().saturating_sub(avail);
            self.input[start..].to_string()
        };
        let in_col = if self.input.is_empty() {
            [0.48, 0.62, 0.72, 0.75]
        } else {
            [0.96, 1.0, 1.0, 1.0]
        };
        self.push_text(in_x + 7.0, in_y + 7.0, scale, prefix, border_col);
        let text_x = in_x + 7.0 + prefix.len() as f32 * 6.0 * scale;
        self.push_text(text_x, in_y + 7.0, scale, &disp_in, in_col);

        // Blinking cyan caret
        if (t * 4.5).sin() > 0.0 {
            let caret_x = if self.input.is_empty() {
                text_x
            } else {
                text_x + disp_in.len() as f32 * 6.0 * scale + 1.0
            };
            self.push_rect(caret_x, in_y + 5.0, 2.0, 15.0, border_col);
        }
    }

    /// Backwards-compatible wrapper for unit tests & compact window fallback.
    pub fn build(&mut self, w: f32, h: f32, mouse_h: f32, t: f32, hovered: bool, live_label: &str) {
        self.verts.clear();
        self.build_anchored(w, h, w * 0.5, mouse_h * 0.5, mouse_h * 0.5, t, hovered, live_label);
    }

    fn push_rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: [f32; 4]) {
        let (x2, y2) = (x + w, y + h);
        self.verts.extend_from_slice(&[
            x,  y,  c[0], c[1], c[2], c[3],
            x2, y,  c[0], c[1], c[2], c[3],
            x2, y2, c[0], c[1], c[2], c[3],
            x,  y,  c[0], c[1], c[2], c[3],
            x2, y2, c[0], c[1], c[2], c[3],
            x,  y2, c[0], c[1], c[2], c[3],
        ]);
    }

    fn push_box(&mut self, x: f32, y: f32, w: f32, h: f32, fill: [f32; 4], border: [f32; 4]) {
        self.push_rect(x, y, w, h, fill);
        let b = 1.5;
        self.push_rect(x, y, w, b, border);
        self.push_rect(x, y + h - b, w, b, border);
        self.push_rect(x, y, b, h, border);
        self.push_rect(x + w - b, y, b, h, border);
    }

    fn push_text(&mut self, mut x: f32, y: f32, scale: f32, s: &str, c: [f32; 4]) {
        for ch in s.chars() {
            let g = glyph_5x7(ch);
            for (row, bits) in g.iter().enumerate() {
                for col in 0..5 {
                    if (bits >> (4 - col)) & 1 != 0 {
                        self.push_rect(x + col as f32 * scale, y + row as f32 * scale, scale, scale, c);
                    }
                }
            }
            x += 6.0 * scale;
        }
    }
}

fn wrap_lines(s: &str, max_cols: usize, max_lines: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in s.split_whitespace() {
        if cur.is_empty() {
            cur.push_str(&word.chars().take(max_cols).collect::<String>());
        } else if cur.len() + 1 + word.len() <= max_cols {
            cur.push(' ');
            cur.push_str(word);
        } else {
            out.push(cur);
            cur = word.chars().take(max_cols).collect();
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    if out.len() > max_lines {
        out.drain(0..out.len() - max_lines);
    }
    out
}

/// Crisp 5x7 uppercase + punctuation pixel font (zero external font libraries!)
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10011, 0b10101, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        '.' => [0, 0, 0, 0, 0, 0b01100, 0b01100],
        ',' => [0, 0, 0, 0, 0b00100, 0b00100, 0b01000],
        ':' => [0, 0b00100, 0b00100, 0, 0b00100, 0b00100, 0],
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100],
        '?' => [0b01110, 0b10001, 0b00010, 0b00100, 0b00100, 0, 0b00100],
        '-' => [0, 0, 0, 0b11111, 0, 0, 0],
        '_' => [0, 0, 0, 0, 0, 0, 0b11111],
        '/' => [0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0, 0],
        '>' => [0b10000, 0b01000, 0b00100, 0b00010, 0b00100, 0b01000, 0b10000],
        '<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        '(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        ')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        '[' => [0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110],
        ']' => [0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110],
        '&' => [0b01100, 0b10010, 0b01100, 0b10101, 0b10010, 0b10010, 0b01101],
        '+' => [0, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0],
        '=' => [0, 0, 0b11111, 0, 0b11111, 0, 0],
        '\'' => [0b00100, 0b00100, 0b01000, 0, 0, 0, 0],
        '"' => [0b01010, 0b01010, 0, 0, 0, 0, 0],
        '·' | '*' => [0, 0, 0b00100, 0b01110, 0b00100, 0, 0],
        '%' => [0b11001, 0b11010, 0b00100, 0b01000, 0b10110, 0b00110, 0],
        _ => [0; 7],
    }
}
