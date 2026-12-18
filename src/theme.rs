//! Colour themes and egui styling. Themes are named palettes in the spirit of VS Code colour
//! themes; each also carries the 16 ANSI colours its terminal uses.

use eframe::egui::{self, Color32, CornerRadius, Stroke};

use crate::k8s::util::Health;

mod system_fonts;

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// Main content background (the editor area in VS Code terms).
    pub bg: Color32,
    pub sidebar: Color32,
    /// The far-left cluster bar (VS Code's activity bar).
    pub hotbar: Color32,
    /// Raised surfaces: top bar, drawers, dialogs, dock.
    pub panel: Color32,
    pub card: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    /// Text drawn on an accent fill.
    pub on_accent: Color32,
    pub ok: Color32,
    pub pending: Color32,
    pub warning: Color32,
    pub error: Color32,
    pub terminal_bg: Color32,
    pub terminal_fg: Color32,
    pub ansi: [Color32; 16],
}

pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    pub dark: bool,
    pub palette: Palette,
}

const fn c(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const fn ansi(colors: [u32; 16]) -> [Color32; 16] {
    let mut out = [Color32::BLACK; 16];
    let mut i = 0;
    while i < 16 {
        out[i] = c(colors[i]);
        i += 1;
    }
    out
}

const WHITE: Color32 = Color32::WHITE;

pub const THEMES: &[Theme] = &[
    Theme {
        id: "kaleido-dark",
        name: "Kaleido Dark",
        dark: true,
        // Near-black neutrals in a few close steps (bar, sidebar, page, raised card) with hairline
        // borders, and the periwinkle of the logo as the accent.
        palette: Palette {
            bg: c(0x111216),
            sidebar: c(0x0d0e11),
            hotbar: c(0x09090b),
            panel: c(0x16171c),
            card: c(0x18191f),
            border: c(0x26282f),
            text: c(0xeceef3),
            muted: c(0xa2a7b4),
            accent: c(0x7178f8),
            on_accent: WHITE,
            ok: c(0x34d399),
            pending: c(0xfbbf24),
            warning: c(0xfb923c),
            error: c(0xf87171),
            terminal_bg: c(0x0b0c0f),
            terminal_fg: c(0xd9dce3),
            ansi: ansi([
                0x26282f, 0xf87171, 0x34d399, 0xfbbf24, 0x7c8cff, 0xc4a5fb, 0x67e8f9, 0xc9ccd4, 0x5b5f6b, 0xfca5a5,
                0x6ee7b7, 0xfcd34d, 0xa5b4fc, 0xddd6fe, 0xa5f3fc, 0xffffff,
            ]),
        },
    },
    Theme {
        id: "kaleido-light",
        name: "Kaleido Light",
        dark: false,
        palette: Palette {
            bg: c(0xf7f7f9),
            sidebar: c(0xf1f1f4),
            hotbar: c(0xe8e8ed),
            panel: c(0xffffff),
            card: c(0xffffff),
            border: c(0xe3e4ea),
            text: c(0x16171c),
            muted: c(0x6b6e7b),
            accent: c(0x5b5ff0),
            on_accent: WHITE,
            ok: c(0x059669),
            pending: c(0xd97706),
            warning: c(0xea580c),
            error: c(0xdc2626),
            terminal_bg: c(0xffffff),
            terminal_fg: c(0x16171c),
            ansi: ansi([
                0x24292f, 0xcf222e, 0x116329, 0x7d4e00, 0x0969da, 0x8250df, 0x1b7c83, 0x6e7781, 0x57606a, 0xa40e26,
                0x1a7f37, 0x633c01, 0x218bff, 0xa475f9, 0x3192aa, 0x8c959f,
            ]),
        },
    },
    Theme {
        id: "one-dark-pro",
        name: "One Dark Pro",
        dark: true,
        palette: Palette {
            bg: c(0x282c34),
            sidebar: c(0x21252b),
            hotbar: c(0x1b1e23),
            panel: c(0x21252b),
            card: c(0x2c313a),
            border: c(0x3a3f4b),
            text: c(0xabb2bf),
            muted: c(0x7f848e),
            accent: c(0x61afef),
            on_accent: c(0x1b1e23),
            ok: c(0x98c379),
            pending: c(0xe5c07b),
            warning: c(0xd19a66),
            error: c(0xe06c75),
            terminal_bg: c(0x21252b),
            terminal_fg: c(0xabb2bf),
            ansi: ansi([
                0x3f4451, 0xe05561, 0x8cc265, 0xd18f52, 0x4aa5f0, 0xc162de, 0x42b3c2, 0xd7dae0, 0x4f5666, 0xff616e,
                0xa5e075, 0xf0a45d, 0x4dc4ff, 0xde73ff, 0x4cd1e0, 0xe6e6e6,
            ]),
        },
    },
    Theme {
        id: "dracula",
        name: "Dracula",
        dark: true,
        palette: Palette {
            bg: c(0x282a36),
            sidebar: c(0x21222c),
            hotbar: c(0x191a21),
            panel: c(0x21222c),
            card: c(0x313342),
            border: c(0x44475a),
            text: c(0xf8f8f2),
            muted: c(0x8f97c4),
            accent: c(0xbd93f9),
            on_accent: c(0x191a21),
            ok: c(0x50fa7b),
            pending: c(0xf1fa8c),
            warning: c(0xffb86c),
            error: c(0xff5555),
            terminal_bg: c(0x21222c),
            terminal_fg: c(0xf8f8f2),
            ansi: ansi([
                0x21222c, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xff79c6, 0x8be9fd, 0xf8f8f2, 0x6272a4, 0xff6e6e,
                0x69ff94, 0xffffa5, 0xd6acff, 0xff92df, 0xa4ffff, 0xffffff,
            ]),
        },
    },
    Theme {
        id: "nord",
        name: "Nord",
        dark: true,
        palette: Palette {
            bg: c(0x2e3440),
            sidebar: c(0x2a2f3a),
            hotbar: c(0x242933),
            panel: c(0x333a47),
            card: c(0x3b4252),
            border: c(0x434c5e),
            text: c(0xd8dee9),
            muted: c(0x8e99ae),
            accent: c(0x88c0d0),
            on_accent: c(0x2e3440),
            ok: c(0xa3be8c),
            pending: c(0xebcb8b),
            warning: c(0xd08770),
            error: c(0xbf616a),
            terminal_bg: c(0x2a2f3a),
            terminal_fg: c(0xd8dee9),
            ansi: ansi([
                0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0, 0x4c566a, 0xbf616a,
                0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
            ]),
        },
    },
    Theme {
        id: "tokyo-night",
        name: "Tokyo Night",
        dark: true,
        palette: Palette {
            bg: c(0x1a1b26),
            sidebar: c(0x16161e),
            hotbar: c(0x121218),
            panel: c(0x1f2335),
            card: c(0x24283b),
            border: c(0x292e42),
            text: c(0xc0caf5),
            muted: c(0x737aa2),
            accent: c(0x7aa2f7),
            on_accent: c(0x16161e),
            ok: c(0x9ece6a),
            pending: c(0xe0af68),
            warning: c(0xff9e64),
            error: c(0xf7768e),
            terminal_bg: c(0x16161e),
            terminal_fg: c(0xc0caf5),
            ansi: ansi([
                0x15161e, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6, 0x414868, 0xf7768e,
                0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
            ]),
        },
    },
    Theme {
        id: "catppuccin-mocha",
        name: "Catppuccin Mocha",
        dark: true,
        palette: Palette {
            bg: c(0x1e1e2e),
            sidebar: c(0x181825),
            hotbar: c(0x11111b),
            panel: c(0x181825),
            card: c(0x262637),
            border: c(0x313244),
            text: c(0xcdd6f4),
            muted: c(0x9399b2),
            accent: c(0xcba6f7),
            on_accent: c(0x11111b),
            ok: c(0xa6e3a1),
            pending: c(0xf9e2af),
            warning: c(0xfab387),
            error: c(0xf38ba8),
            terminal_bg: c(0x181825),
            terminal_fg: c(0xcdd6f4),
            ansi: ansi([
                0x45475a, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xbac2de, 0x585b70, 0xf38ba8,
                0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xa6adc8,
            ]),
        },
    },
    Theme {
        id: "catppuccin-latte",
        name: "Catppuccin Latte",
        dark: false,
        palette: Palette {
            bg: c(0xeff1f5),
            sidebar: c(0xe6e9ef),
            hotbar: c(0xdce0e8),
            panel: c(0xf7f8fa),
            card: c(0xf7f8fa),
            border: c(0xccd0da),
            text: c(0x4c4f69),
            muted: c(0x7c7f93),
            accent: c(0x8839ef),
            on_accent: WHITE,
            ok: c(0x40a02b),
            pending: c(0xdf8e1d),
            warning: c(0xfe640b),
            error: c(0xd20f39),
            terminal_bg: c(0xf7f8fa),
            terminal_fg: c(0x4c4f69),
            ansi: ansi([
                0x5c5f77, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xacb0be, 0x6c6f85, 0xd20f39,
                0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xbcc0cc,
            ]),
        },
    },
    Theme {
        id: "gruvbox-dark",
        name: "Gruvbox Dark",
        dark: true,
        palette: Palette {
            bg: c(0x282828),
            sidebar: c(0x1d2021),
            hotbar: c(0x171a1a),
            panel: c(0x32302f),
            card: c(0x3c3836),
            border: c(0x504945),
            text: c(0xebdbb2),
            muted: c(0xa89984),
            accent: c(0xfabd2f),
            on_accent: c(0x282828),
            ok: c(0xb8bb26),
            pending: c(0xfabd2f),
            warning: c(0xfe8019),
            error: c(0xfb4934),
            terminal_bg: c(0x1d2021),
            terminal_fg: c(0xebdbb2),
            ansi: ansi([
                0x282828, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984, 0x928374, 0xfb4934,
                0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
            ]),
        },
    },
    Theme {
        id: "solarized-dark",
        name: "Solarized Dark",
        dark: true,
        palette: Palette {
            bg: c(0x002b36),
            sidebar: c(0x00212b),
            hotbar: c(0x001b23),
            panel: c(0x073642),
            card: c(0x0a3d4a),
            border: c(0x124d5c),
            text: c(0x93a1a1),
            muted: c(0x6c8189),
            accent: c(0x268bd2),
            on_accent: WHITE,
            ok: c(0x859900),
            pending: c(0xb58900),
            warning: c(0xcb4b16),
            error: c(0xdc322f),
            terminal_bg: c(0x00212b),
            terminal_fg: c(0x93a1a1),
            ansi: ansi([
                0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5, 0x586e75, 0xcb4b16,
                0x93a11a, 0xc59a20, 0x839496, 0x6c71c4, 0x93a1a1, 0xfdf6e3,
            ]),
        },
    },
    Theme {
        id: "solarized-light",
        name: "Solarized Light",
        dark: false,
        palette: Palette {
            bg: c(0xfdf6e3),
            sidebar: c(0xeee8d5),
            hotbar: c(0xe4ddc8),
            panel: c(0xfffbf0),
            card: c(0xfffbf0),
            border: c(0xddd6c1),
            text: c(0x586e75),
            muted: c(0x8c9a9c),
            accent: c(0x268bd2),
            on_accent: WHITE,
            ok: c(0x859900),
            pending: c(0xb58900),
            warning: c(0xcb4b16),
            error: c(0xdc322f),
            terminal_bg: c(0xfdf6e3),
            terminal_fg: c(0x586e75),
            ansi: ansi([
                0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5, 0x586e75, 0xcb4b16,
                0x5f6f00, 0x8a6a00, 0x839496, 0x6c71c4, 0x1f7f78, 0x93a1a1,
            ]),
        },
    },
    Theme {
        id: "github-dark",
        name: "GitHub Dark",
        dark: true,
        palette: Palette {
            bg: c(0x0d1117),
            sidebar: c(0x010409),
            hotbar: c(0x010409),
            panel: c(0x161b22),
            card: c(0x161b22),
            border: c(0x30363d),
            text: c(0xe6edf3),
            muted: c(0x7d8590),
            accent: c(0x2f81f7),
            on_accent: WHITE,
            ok: c(0x3fb950),
            pending: c(0xd29922),
            warning: c(0xdb6d28),
            error: c(0xf85149),
            terminal_bg: c(0x010409),
            terminal_fg: c(0xe6edf3),
            ansi: ansi([
                0x484f58, 0xff7b72, 0x3fb950, 0xd29922, 0x58a6ff, 0xbc8cff, 0x39c5cf, 0xb1bac4, 0x6e7681, 0xffa198,
                0x56d364, 0xe3b341, 0x79c0ff, 0xd2a8ff, 0x56d4dd, 0xffffff,
            ]),
        },
    },
    Theme {
        id: "github-light",
        name: "GitHub Light",
        dark: false,
        palette: Palette {
            bg: c(0xffffff),
            sidebar: c(0xf6f8fa),
            hotbar: c(0xeaeef2),
            panel: c(0xf6f8fa),
            card: c(0xffffff),
            border: c(0xd0d7de),
            text: c(0x1f2328),
            muted: c(0x656d76),
            accent: c(0x0969da),
            on_accent: WHITE,
            ok: c(0x1a7f37),
            pending: c(0x9a6700),
            warning: c(0xbc4c00),
            error: c(0xcf222e),
            terminal_bg: c(0xffffff),
            terminal_fg: c(0x1f2328),
            ansi: ansi([
                0x24292f, 0xcf222e, 0x116329, 0x4d2d00, 0x0969da, 0x8250df, 0x1b7c83, 0x6e7781, 0x57606a, 0xa40e26,
                0x1a7f37, 0x633c01, 0x218bff, 0xa475f9, 0x3192aa, 0x8c959f,
            ]),
        },
    },
    Theme {
        id: "monokai",
        name: "Monokai",
        dark: true,
        palette: Palette {
            bg: c(0x272822),
            sidebar: c(0x1e1f1c),
            hotbar: c(0x171814),
            panel: c(0x2d2e27),
            card: c(0x34352d),
            border: c(0x414339),
            text: c(0xf8f8f2),
            muted: c(0x90908a),
            accent: c(0x66d9ef),
            on_accent: c(0x1e1f1c),
            ok: c(0xa6e22e),
            pending: c(0xe6db74),
            warning: c(0xfd971f),
            error: c(0xf92672),
            terminal_bg: c(0x1e1f1c),
            terminal_fg: c(0xf8f8f2),
            ansi: ansi([
                0x333333, 0xc4265e, 0x86b42b, 0xb3b42b, 0x6a7ec8, 0x8c6bc8, 0x56adbc, 0xe3e3dd, 0x666666, 0xf92672,
                0xa6e22e, 0xe2e22e, 0x819aff, 0xae81ff, 0x66d9ef, 0xf8f8f2,
            ]),
        },
    },
    Theme {
        id: "rose-pine",
        name: "Rosé Pine",
        dark: true,
        palette: Palette {
            bg: c(0x191724),
            sidebar: c(0x1f1d2e),
            hotbar: c(0x16141f),
            panel: c(0x1f1d2e),
            card: c(0x26233a),
            border: c(0x2f2c44),
            text: c(0xe0def4),
            muted: c(0x908caa),
            accent: c(0xc4a7e7),
            on_accent: c(0x191724),
            ok: c(0x9ccfd8),
            pending: c(0xf6c177),
            warning: c(0xebbcba),
            error: c(0xeb6f92),
            terminal_bg: c(0x1f1d2e),
            terminal_fg: c(0xe0def4),
            ansi: ansi([
                0x26233a, 0xeb6f92, 0x31748f, 0xf6c177, 0x9ccfd8, 0xc4a7e7, 0xebbcba, 0xe0def4, 0x6e6a86, 0xeb6f92,
                0x31748f, 0xf6c177, 0x9ccfd8, 0xc4a7e7, 0xebbcba, 0xe0def4,
            ]),
        },
    },
    Theme {
        id: "night-owl",
        name: "Night Owl",
        dark: true,
        palette: Palette {
            bg: c(0x011627),
            sidebar: c(0x010e1a),
            hotbar: c(0x010b14),
            panel: c(0x0b2942),
            card: c(0x112b45),
            border: c(0x1d3b53),
            text: c(0xd6deeb),
            muted: c(0x7a8fa6),
            accent: c(0x82aaff),
            on_accent: c(0x011627),
            ok: c(0x22da6e),
            pending: c(0xecc48d),
            warning: c(0xf78c6c),
            error: c(0xef5350),
            terminal_bg: c(0x010e1a),
            terminal_fg: c(0xd6deeb),
            ansi: ansi([
                0x011627, 0xef5350, 0x22da6e, 0xaddb67, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff, 0x575656, 0xef5350,
                0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
            ]),
        },
    },
    Theme {
        id: "palenight",
        name: "Palenight",
        dark: true,
        palette: Palette {
            bg: c(0x292d3e),
            sidebar: c(0x232635),
            hotbar: c(0x1b1e2b),
            panel: c(0x2f3347),
            card: c(0x34394f),
            border: c(0x444b6a),
            text: c(0xa6accd),
            muted: c(0x7a81a8),
            accent: c(0x82aaff),
            on_accent: c(0x292d3e),
            ok: c(0xc3e88d),
            pending: c(0xffcb6b),
            warning: c(0xf78c6c),
            error: c(0xff5370),
            terminal_bg: c(0x1b1e2b),
            terminal_fg: c(0xa6accd),
            ansi: ansi([
                0x292d3e, 0xf07178, 0xc3e88d, 0xffcb6b, 0x82aaff, 0xc792ea, 0x89ddff, 0xd0d0d0, 0x434758, 0xff8b92,
                0xddffa7, 0xffe585, 0x9cc4ff, 0xe1acff, 0xa3f7ff, 0xffffff,
            ]),
        },
    },
    Theme {
        id: "ayu-dark",
        name: "Ayu Dark",
        dark: true,
        palette: Palette {
            bg: c(0x0b0e14),
            sidebar: c(0x0d1017),
            hotbar: c(0x07090d),
            panel: c(0x11151c),
            card: c(0x151a23),
            border: c(0x1f2430),
            text: c(0xbfbdb6),
            muted: c(0x6c7380),
            accent: c(0xe6b450),
            on_accent: c(0x0b0e14),
            ok: c(0xaad94c),
            pending: c(0xffb454),
            warning: c(0xff8f40),
            error: c(0xf26d78),
            terminal_bg: c(0x07090d),
            terminal_fg: c(0xbfbdb6),
            ansi: ansi([
                0x11151c, 0xea6c73, 0x7fd962, 0xf9af4f, 0x53bdfa, 0xcda1fa, 0x90e1c6, 0xc7c7c7, 0x686868, 0xf07178,
                0xaad94c, 0xffb454, 0x59c2ff, 0xd2a6ff, 0x95e6cb, 0xffffff,
            ]),
        },
    },
    Theme {
        id: "everforest",
        name: "Everforest Dark",
        dark: true,
        palette: Palette {
            bg: c(0x2d353b),
            sidebar: c(0x272e33),
            hotbar: c(0x232a2e),
            panel: c(0x343f44),
            card: c(0x3d484d),
            border: c(0x475258),
            text: c(0xd3c6aa),
            muted: c(0x859289),
            accent: c(0xa7c080),
            on_accent: c(0x232a2e),
            ok: c(0xa7c080),
            pending: c(0xdbbc7f),
            warning: c(0xe69875),
            error: c(0xe67e80),
            terminal_bg: c(0x232a2e),
            terminal_fg: c(0xd3c6aa),
            ansi: ansi([
                0x343f44, 0xe67e80, 0xa7c080, 0xdbbc7f, 0x7fbbb3, 0xd699b6, 0x83c092, 0xd3c6aa, 0x475258, 0xe67e80,
                0xa7c080, 0xdbbc7f, 0x7fbbb3, 0xd699b6, 0x83c092, 0xd3c6aa,
            ]),
        },
    },
    Theme {
        id: "kanagawa",
        name: "Kanagawa",
        dark: true,
        palette: Palette {
            bg: c(0x1f1f28),
            sidebar: c(0x1a1a22),
            hotbar: c(0x16161d),
            panel: c(0x2a2a37),
            card: c(0x363646),
            border: c(0x54546d),
            text: c(0xdcd7ba),
            muted: c(0x727169),
            accent: c(0x7e9cd8),
            on_accent: c(0x16161d),
            ok: c(0x98bb6c),
            pending: c(0xe6c384),
            warning: c(0xffa066),
            error: c(0xe82424),
            terminal_bg: c(0x16161d),
            terminal_fg: c(0xdcd7ba),
            ansi: ansi([
                0x16161d, 0xc34043, 0x76946a, 0xc0a36e, 0x7e9cd8, 0x957fb8, 0x6a9589, 0xc8c093, 0x727169, 0xe82424,
                0x98bb6c, 0xe6c384, 0x7fb4ca, 0x938aa9, 0x7aa89f, 0xdcd7ba,
            ]),
        },
    },
    Theme {
        id: "material-ocean",
        name: "Material Ocean",
        dark: true,
        palette: Palette {
            bg: c(0x0f111a),
            sidebar: c(0x090b10),
            hotbar: c(0x07080d),
            panel: c(0x141622),
            card: c(0x1a1c2a),
            border: c(0x292d3e),
            text: c(0x8f93a2),
            muted: c(0x515772),
            accent: c(0x84a0ff),
            on_accent: c(0x0f111a),
            ok: c(0xc3e88d),
            pending: c(0xffcb6b),
            warning: c(0xf78c6c),
            error: c(0xff5370),
            terminal_bg: c(0x090b10),
            terminal_fg: c(0xa6accd),
            ansi: ansi([
                0x0f111a, 0xf07178, 0xc3e88d, 0xffcb6b, 0x82aaff, 0xc792ea, 0x89ddff, 0xa6accd, 0x4b526d, 0xff5370,
                0xc3e88d, 0xffcb6b, 0x82aaff, 0xc792ea, 0x89ddff, 0xffffff,
            ]),
        },
    },
    Theme {
        id: "cobalt",
        name: "Cobalt",
        dark: true,
        palette: Palette {
            bg: c(0x15232d),
            sidebar: c(0x122029),
            hotbar: c(0x0d1a22),
            panel: c(0x1a2e3b),
            card: c(0x1f3647),
            border: c(0x2c4a5e),
            text: c(0xe1efff),
            muted: c(0x7f9bb3),
            accent: c(0xffc600),
            on_accent: c(0x15232d),
            ok: c(0x3ad900),
            pending: c(0xffc600),
            warning: c(0xff9d00),
            error: c(0xff628c),
            terminal_bg: c(0x0d1a22),
            terminal_fg: c(0xe1efff),
            ansi: ansi([
                0x15232d, 0xff628c, 0x3ad900, 0xffc600, 0x0088ff, 0xfb94ff, 0x80fcff, 0xffffff, 0x3d5a70, 0xff628c,
                0x3ad900, 0xffe14d, 0x40a8ff, 0xfda5ff, 0xa6fdff, 0xffffff,
            ]),
        },
    },
    Theme {
        id: "synthwave",
        name: "Synthwave",
        dark: true,
        palette: Palette {
            bg: c(0x262335),
            sidebar: c(0x2a2139),
            hotbar: c(0x1e1b2c),
            panel: c(0x2f2b45),
            card: c(0x36334f),
            border: c(0x463f6b),
            text: c(0xf4eefc),
            muted: c(0x8e87ad),
            accent: c(0xff7edb),
            on_accent: c(0x262335),
            ok: c(0x72f1b8),
            pending: c(0xfede5d),
            warning: c(0xf97e72),
            error: c(0xfe4450),
            terminal_bg: c(0x1e1b2c),
            terminal_fg: c(0xf4eefc),
            ansi: ansi([
                0x262335, 0xfe4450, 0x72f1b8, 0xfede5d, 0x03edf9, 0xff7edb, 0x36f9f6, 0xf4eefc, 0x614d85, 0xfe4450,
                0x72f1b8, 0xfff951, 0x03edf9, 0xff7edb, 0x36f9f6, 0xffffff,
            ]),
        },
    },
    Theme {
        id: "horizon",
        name: "Horizon",
        dark: true,
        palette: Palette {
            bg: c(0x1c1e26),
            sidebar: c(0x16161c),
            hotbar: c(0x12131a),
            panel: c(0x232530),
            card: c(0x2e303e),
            border: c(0x3b3e50),
            text: c(0xd5d8da),
            muted: c(0x8b8d9a),
            accent: c(0xe95678),
            on_accent: c(0x1c1e26),
            ok: c(0x29d398),
            pending: c(0xfab795),
            warning: c(0xfac29a),
            error: c(0xe95678),
            terminal_bg: c(0x16161c),
            terminal_fg: c(0xd5d8da),
            ansi: ansi([
                0x16161c, 0xe95678, 0x29d398, 0xfab795, 0x26bbd9, 0xee64ac, 0x59e1e3, 0xd5d8da, 0x5b5858, 0xec6a88,
                0x3fdaa4, 0xfbc3a7, 0x3fc4de, 0xf075b5, 0x6be6e6, 0xd5d8da,
            ]),
        },
    },
    Theme {
        id: "midnight",
        name: "Midnight",
        dark: true,
        palette: Palette {
            bg: c(0x000000),
            sidebar: c(0x0a0a0c),
            hotbar: c(0x000000),
            panel: c(0x101114),
            card: c(0x17181d),
            border: c(0x26272e),
            text: c(0xe6e6ea),
            muted: c(0x80818c),
            accent: c(0x8ab4ff),
            on_accent: c(0x000000),
            ok: c(0x4ade80),
            pending: c(0xfacc15),
            warning: c(0xfb923c),
            error: c(0xf87171),
            terminal_bg: c(0x000000),
            terminal_fg: c(0xe6e6ea),
            ansi: ansi([
                0x17181d, 0xf87171, 0x4ade80, 0xfacc15, 0x8ab4ff, 0xc4a1ff, 0x67e8f9, 0xd4d4d8, 0x52525b, 0xfca5a5,
                0x86efac, 0xfde047, 0xb3d0ff, 0xdac6ff, 0xa5f3fc, 0xffffff,
            ]),
        },
    },
];

/// Relative luminance of a colour, as WCAG defines it: 0 for black, 1 for white.
fn luminance(c: Color32) -> f32 {
    let channel = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
}

/// WCAG contrast ratio between two colours, from 1 (none) to 21 (black on white).
fn contrast(a: Color32, b: Color32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// The theme with this id. Unknown ids, including the old `Dark`/`Light` settings values, map to
/// the matching Kaleido theme.
pub fn theme(id: &str) -> &'static Theme {
    let id = match id {
        "Dark" | "dark" => "kaleido-dark",
        "Light" | "light" => "kaleido-light",
        other => other,
    };
    THEMES.iter().find(|t| t.id == id).unwrap_or(&THEMES[0])
}

impl Palette {
    pub fn health(&self, health: Health) -> Color32 {
        match health {
            Health::Ok => self.ok,
            Health::Pending => self.pending,
            Health::Warning => self.warning,
            Health::Error => self.error,
            Health::Neutral => self.muted,
        }
    }

    /// `color` blended over `base`, for tinted fills that stay opaque.
    pub fn tint(&self, color: Color32, base: Color32, amount: f32) -> Color32 {
        let mix = |a: u8, b: u8| (f32::from(a) * (1.0 - amount) + f32::from(b) * amount).round() as u8;
        Color32::from_rgb(
            mix(base.r(), color.r()),
            mix(base.g(), color.g()),
            mix(base.b(), color.b()),
        )
    }

    /// Background for hovered rows and items.
    pub fn hover(&self) -> Color32 {
        self.tint(self.text, self.bg, 0.05)
    }

    /// Background for the selected row or item.
    pub fn selected(&self) -> Color32 {
        self.tint(self.accent, self.bg, 0.18)
    }

    /// Fill of every input: text fields, search boxes, selects and number fields.
    pub fn field(&self) -> Color32 {
        self.tint(self.text, self.bg, 0.045)
    }

    /// `color` as the fill of a button labelled in `text`, moved just far enough from the text's
    /// brightness for a 4.5:1 contrast (WCAG AA). Dark themes pick light accents and status colours
    /// so they read on a dark page, and white on those is faint without this.
    pub fn solid(&self, color: Color32, text: Color32) -> Color32 {
        let toward = if luminance(text) > 0.5 {
            Color32::BLACK
        } else {
            Color32::WHITE
        };
        let mut fill = color;
        for _ in 0..20 {
            if contrast(fill, text) >= 4.5 {
                break;
            }
            fill = self.tint(toward, fill, 0.04);
        }
        fill
    }

    /// Whether this is a dark palette, from the brightness of its page background.
    pub fn is_dark(&self) -> bool {
        let [r, g, b, _] = self.bg.to_array();
        (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000 < 128
    }

    /// The soft shadow under cards: wide and faint, so a card reads as lifted rather than outlined.
    pub fn card_shadow(&self) -> egui::Shadow {
        egui::Shadow {
            offset: [0, 4],
            blur: 16,
            spread: 0,
            color: Color32::from_black_alpha(if self.is_dark() { 60 } else { 14 }),
        }
    }
}

/// Scales the whole interface, text and controls together. Our own shortcuts and the Font size
/// preference drive it, so egui's built-in Ctrl +/- zoom is switched off.
pub fn apply_scale(ctx: &egui::Context, scale: f32) {
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    if (ctx.zoom_factor() - scale).abs() > f32::EPSILON {
        ctx.set_zoom_factor(scale);
    }
}

/// Width in points of every scroll bar while the pointer is elsewhere.
const SCROLL_BAR_WIDTH: f32 = 4.0;

/// Width in points of the strip a scroll bar can be grabbed by. egui senses interaction across
/// [`SCROLL_BAR_HOVER_WIDTH`] whether or not the bar is showing its hover width, so this is what
/// decides how easy a thin bar — and a small handle inside a long list — is to catch and drag.
const SCROLL_BAR_HOVER_WIDTH: f32 = 8.0;

pub fn apply(ctx: &egui::Context, theme: &Theme) {
    let p = theme.palette;
    let mut visuals = if theme.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = p.bg;
    visuals.window_fill = p.panel;
    visuals.window_stroke = Stroke::new(1.0, p.border);
    visuals.window_corner_radius = CornerRadius::same(crate::ui::radius::XL);
    visuals.menu_corner_radius = CornerRadius::same(crate::ui::radius::L);
    visuals.extreme_bg_color = if theme.dark { p.terminal_bg } else { p.card };
    visuals.text_edit_bg_color = Some(p.field());
    visuals.faint_bg_color = p.tint(p.text, p.bg, 0.025);
    visuals.code.bg_color = p.card;
    visuals.override_text_color = Some(p.text);
    visuals.hyperlink_color = p.accent;
    visuals.selection.bg_fill = p.tint(p.accent, p.bg, 0.3);
    // Focus rings and the open state of fields use the accent rather than plain text colour.
    visuals.selection.stroke = Stroke::new(1.0, p.tint(p.accent, p.text, 0.15));
    visuals.warn_fg_color = p.warning;
    visuals.error_fg_color = p.error;

    let w = &mut visuals.widgets;
    w.noninteractive.bg_fill = p.panel;
    w.noninteractive.weak_bg_fill = p.panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    w.inactive.bg_fill = p.card;
    w.inactive.weak_bg_fill = p.tint(p.text, p.panel, 0.06);
    w.inactive.bg_stroke = Stroke::new(1.0, p.border);
    w.inactive.fg_stroke = Stroke::new(1.0, p.text);
    w.hovered.bg_fill = p.tint(p.text, p.panel, 0.12);
    w.hovered.weak_bg_fill = p.tint(p.text, p.panel, 0.12);
    w.hovered.bg_stroke = Stroke::new(1.0, p.tint(p.accent, p.border, 0.5));
    w.hovered.fg_stroke = Stroke::new(1.5, p.text);
    w.active.bg_fill = p.tint(p.accent, p.panel, 0.35);
    w.active.weak_bg_fill = p.tint(p.accent, p.panel, 0.35);
    w.active.bg_stroke = Stroke::new(1.0, p.accent);
    w.active.fg_stroke = Stroke::new(1.5, p.text);
    w.open.bg_fill = p.tint(p.accent, p.panel, 0.2);
    w.open.weak_bg_fill = p.tint(p.accent, p.panel, 0.2);
    w.open.bg_stroke = Stroke::new(1.0, p.accent);
    for widget in [
        &mut w.noninteractive,
        &mut w.inactive,
        &mut w.hovered,
        &mut w.active,
        &mut w.open,
    ] {
        widget.corner_radius = CornerRadius::same(crate::ui::radius::M);
        widget.expansion = 0.0;
    }
    visuals.popup_shadow = egui::Shadow {
        offset: [0, 10],
        blur: 32,
        spread: 0,
        color: Color32::from_black_alpha(if theme.dark { 120 } else { 28 }),
    };
    visuals.window_shadow = visuals.popup_shadow;
    ctx.set_visuals(visuals);

    let mut style = (*ctx.global_style()).clone();
    style.spacing.item_spacing = egui::vec2(crate::ui::space::S, crate::ui::space::XS);
    style.spacing.button_padding = egui::vec2(crate::ui::space::M, crate::ui::space::XS);
    style.spacing.interact_size.y = 20.0;
    style.spacing.menu_margin = egui::Margin::same(crate::ui::space::S as i8);
    // Scroll bars float over the content: a 4 point sliver at rest that swells to an 8 point
    // strip when the pointer comes near. The wider strip is not only looks — it is the whole hit
    // zone, and the only way a thin bar with a small handle stays draggable.
    style.spacing.scroll.bar_width = SCROLL_BAR_HOVER_WIDTH;
    style.spacing.scroll.floating_width = SCROLL_BAR_WIDTH;
    // Wheel and scroll-to targets apply instantly: egui's animated scrolling keeps chasing a
    // target computed from stale offsets, which reads as the view drifting after the wheel
    // stops — the chat transcript must land exactly where the wheeling left it.
    style.scroll_animation = egui::style::ScrollAnimation::none();
    use egui::{FontFamily::Proportional, FontId, TextStyle};
    // The same scale as `ui::text`: interface styles are steps of it, so egui's own widgets land on
    // the app's sizes rather than a point beside them.
    style.text_styles = [
        (TextStyle::Small, FontId::new(crate::ui::text::XS, Proportional)),
        // Keep interface text and controls at the same scale.
        (TextStyle::Body, FontId::new(crate::ui::text::M, Proportional)),
        (TextStyle::Button, FontId::new(crate::ui::text::M, Proportional)),
        (TextStyle::Heading, FontId::new(crate::ui::text::XXL, Proportional)),
        (
            TextStyle::Monospace,
            FontId::new(crate::ui::text::S, egui::FontFamily::Monospace),
        ),
    ]
    .into();
    ctx.set_global_style(style);
}

/// A stable, readable colour for a cluster avatar, derived from its name.
pub fn avatar_color(name: &str) -> Color32 {
    let hash = name.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b));
    let hue = (hash % 360) as f32 / 360.0;
    egui::ecolor::Hsva::new(hue, 0.55, 0.62, 1.0).into()
}

/// The words a cluster name is made of, split on anything that isn't a letter or a digit.
fn words(name: &str) -> Vec<&str> {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Up to two initials for a cluster name: `gke-prod-asia` → `GP`.
pub fn initials(name: &str) -> String {
    let parts = words(name);
    let mut out: String = parts.iter().take(2).filter_map(|s| s.chars().next()).collect();
    if out.len() < 2
        && let Some(first) = parts.first()
    {
        out = first.chars().take(2).collect();
    }
    out.to_uppercase()
}

/// Words that name the environment a cluster runs in. A project's clusters are usually called
/// `<platform>-<project>-<env>`, so the environment is the part that tells them apart.
const ENVIRONMENTS: [&str; 13] = [
    "dev",
    "develop",
    "development",
    "prd",
    "prod",
    "production",
    "uat",
    "sit",
    "stg",
    "stage",
    "staging",
    "test",
    "qa",
];

/// What a cluster avatar shows: the environment the cluster runs in when its name has one, else
/// its [`initials`]. `GKE TAGTHAi DEV`, `GKE TAGTHAi PRD` and `GKE TAGTHAi UAT` all shorten to
/// `GT`, which makes three different clusters look the same; `DEV`, `PRD` and `UAT` do not.
pub fn avatar_label(name: &str) -> String {
    fn is_env(part: &str) -> bool {
        ENVIRONMENTS.iter().any(|e| part.eq_ignore_ascii_case(e))
    }
    let parts = words(name);
    // The name needs two words of its own besides the environment: `dev-1` is one of several dev
    // clusters and keeps `D1`, while the environment shows on names that would collide without it.
    if parts.iter().filter(|part| !is_env(part)).count() >= 2
        && let Some(env) = parts.iter().rev().find(|part| is_env(part))
    {
        return env.chars().take(3).collect::<String>().to_uppercase();
    }
    initials(name)
}

pub const DEFAULT_UI_FONT: &str = "Open Sans";
pub const DEFAULT_TERMINAL_FONT: &str = "Roboto Mono";

/// The fonts in a font setting, VS Code style: names separated by commas, each optionally quoted,
/// tried in order. Blank means the default.
pub fn font_list(setting: &str) -> Vec<&str> {
    setting
        .split(',')
        .map(|name| name.trim().trim_matches(|c| c == '\'' || c == '"').trim())
        .filter(|name| !name.is_empty())
        .collect()
}

/// Whether the font `name` can be used: bundled with Kaleido or installed.
pub fn font_installed(name: &str) -> bool {
    BUNDLED_FONTS.iter().any(|bundled| bundled.eq_ignore_ascii_case(name)) || system_fonts::installed(name)
}

/// Fonts Kaleido carries itself; Hack is egui's monospace font.
const BUNDLED_FONTS: [&str; 4] = [DEFAULT_UI_FONT, DEFAULT_TERMINAL_FONT, "Inter", "Hack"];

fn terminal_family() -> egui::FontFamily {
    egui::FontFamily::Name("terminal".into())
}

pub fn terminal_font(size: f32) -> egui::FontId {
    egui::FontId::new(size, terminal_family())
}

/// Keep installed fallbacks ahead of bundled ones. Inter covers arrows and
/// checkmarks missing from Open Sans and egui's icon font. The terminal
/// inherits these fallbacks from the monospace chain.
fn finish_font_families(fonts: &mut egui::FontDefinitions) {
    for (name, bytes) in [
        ("inter-symbols", INTER),
        (
            "thai",
            include_bytes!("../assets/fonts/NotoSansThai-Regular.ttf").as_slice(),
        ),
    ] {
        if fonts.font_data.contains_key(name) {
            continue;
        }
        fonts
            .font_data
            .insert(name.into(), std::sync::Arc::new(egui::FontData::from_static(bytes)));
        for family in [
            egui::FontFamily::Proportional,
            egui::FontFamily::Monospace,
            medium(),
            semibold(),
        ] {
            fonts.families.entry(family).or_default().push(name.into());
        }
    }

    fonts.font_data.insert(
        "roboto-mono".into(),
        std::sync::Arc::new(egui::FontData::from_static(ROBOTO_MONO)),
    );
    let mut chain = fonts.families[&egui::FontFamily::Monospace].clone();
    chain.insert(0, "roboto-mono".into());
    fonts.families.insert(terminal_family(), chain);
}

const OPEN_SANS: &[u8] = include_bytes!("../assets/fonts/OpenSans.ttf");
const ROBOTO_MONO: &[u8] = include_bytes!("../assets/fonts/RobotoMono.ttf");
const INTER: &[u8] = include_bytes!("../assets/fonts/Inter.ttf");

pub fn chat_family() -> egui::FontFamily {
    egui::FontFamily::Name("ai-chat".into())
}

pub fn chat_semibold_family() -> egui::FontFamily {
    egui::FontFamily::Name("ai-chat-semibold".into())
}

fn variable_font(bytes: &'static [u8], weight: f32) -> egui::FontData {
    egui::FontData::from_static(bytes).tweak(egui::FontTweak {
        coords: egui::epaint::text::VariationCoords::new([(b"wght", weight)]),
        ..Default::default()
    })
}

/// The font family for medium-weight text (500): buttons, pills, the selected sidebar row.
pub fn medium() -> egui::FontFamily {
    egui::FontFamily::Name("medium".into())
}

/// The font family for semibold text (600): titles, figures, section labels.
pub fn semibold() -> egui::FontFamily {
    egui::FontFamily::Name("semibold".into())
}

/// Real weights for [`egui::RichText`]. egui's `strong()` only brightens the colour, which a
/// single-weight font can't do better. These helpers choose a distinct weight.
pub trait Weight {
    /// [`medium`] weight.
    fn medium(self) -> Self;
    /// [`semibold`] weight, with egui's strong colour.
    fn semibold(self) -> Self;
}

impl Weight for egui::RichText {
    fn medium(self) -> Self {
        self.family(medium())
    }

    fn semibold(self) -> Self {
        self.strong().family(semibold())
    }
}

/// Open Sans for proportional text, with egui's symbol and emoji fonts as fallbacks.
fn font_definitions() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    let fallbacks = fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    for (name, weight, family) in [
        ("open-sans", 400.0, egui::FontFamily::Proportional),
        ("open-sans-medium", 500.0, medium()),
        ("open-sans-semibold", 600.0, semibold()),
    ] {
        // Open Sans leaves more space above its capitals than below the baseline.
        // Move the ink only, preserving the line box, caret and fallback font metrics.
        let mut font = variable_font(OPEN_SANS, weight);
        font.tweak.y_offset = -1.0;
        fonts.font_data.insert(name.into(), std::sync::Arc::new(font));
        let mut chain = vec![name.to_string()];
        chain.extend(fallbacks.iter().cloned());
        fonts.families.insert(family, chain);
    }
    fonts
}

/// Installs the interface fonts without looking at the system's, so text renders the same on
/// every machine: for the demo and UI tests.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = font_definitions();
    finish_font_families(&mut fonts);
    ctx.set_fonts(fonts);
}

/// A system font that supplies the glyphs of one writing system the interface font lacks.
struct ScriptFont {
    name: &'static str,
    /// fontconfig family names, in order of preference (Linux).
    families: &'static [&'static str],
    /// Lowercase file-name fragments, in order of preference (Windows and macOS).
    files: &'static [&'static str],
}

/// The first system font found for each script, in this order. Text in a script the interface font
/// has no glyphs for is drawn with these instead of empty boxes.
const SCRIPT_FALLBACKS: &[ScriptFont] = &[
    ScriptFont {
        name: "thai",
        families: &["Noto Sans Thai", "Leelawadee UI", "Thonburi", "Sarabun"],
        files: &["notosansthai", "leelawadeeui", "leelawui", "thonburi", "sarabun"],
    },
    ScriptFont {
        name: "cjk",
        families: &[
            "Noto Sans CJK",
            "Noto Sans CJK JP",
            "Microsoft YaHei",
            "PingFang",
            "Hiragino Sans",
        ],
        files: &["notosanscjk", "msyh", "pingfang", "hiragino"],
    },
];

/// The `cjk` entry's id in [`SCRIPT_FALLBACKS`]; its font loads only on request (see [`cjk_font`]).
const CJK_FONT_ID: &str = "cjk";

/// Installs the interface fonts, then adds system fonts as fallbacks for glyphs they lack: a
/// Nerd Font for the powerline and icon glyphs shell prompts use, DejaVu Sans Mono for box
/// drawing, and a Thai font (see [`SCRIPT_FALLBACKS`]). The CJK one joins only when the user
/// turns it on in settings: it holds 15-20 MB for the whole run (see [`cjk_font`]).
pub fn install_fallback_fonts(ctx: &egui::Context) {
    install_selected_fonts(ctx, &crate::settings::Settings::default());
}

pub fn install_selected_fonts(ctx: &egui::Context, settings: &crate::settings::Settings) {
    static DEFAULTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
    let mut fonts = DEFAULTS.get_or_init(fonts_with_system_fallbacks).clone();
    // The CJK fallback rides in only when the setting asks for it, at the end of every fallback
    // chain — the place the base build used to keep it.
    if settings.cjk_fallback
        && let Some(font) = cjk_font()
    {
        fonts.font_data.insert(CJK_FONT_ID.into(), font);
        for family in [
            egui::FontFamily::Monospace,
            egui::FontFamily::Proportional,
            medium(),
            semibold(),
        ] {
            fonts.families.entry(family).or_default().push(CJK_FONT_ID.into());
        }
    }
    // The first font of the list that is there wins; the bundled default stays behind it.
    for name in font_list(&settings.terminal_font_family) {
        if name.eq_ignore_ascii_case(DEFAULT_TERMINAL_FONT) {
            break;
        }
        if name.eq_ignore_ascii_case("Hack") {
            let chain = fonts.families[&egui::FontFamily::Monospace].clone();
            fonts.families.insert(terminal_family(), chain);
            break;
        }
        if let Some(font) = system_fonts::load(name, 400.0, true) {
            prepend_font(&mut fonts, "terminal-selected", terminal_family(), font);
            break;
        }
    }
    // The chat families exist whenever a chat font is set, since the chat page switches to them;
    // without an installed font from the list they are the interface's.
    if let Some(setting) = &settings.ai_chat_font_family {
        let chosen = font_list(setting)
            .into_iter()
            .find_map(|name| Some((name, load_proportional(name, 400.0)?)));
        let (regular, semibold_font) = match chosen {
            Some((name, regular)) => (Some(regular), load_proportional(name, 600.0)),
            None => (None, None),
        };
        for (id, family, fallback, font) in [
            ("chat-regular", chat_family(), egui::FontFamily::Proportional, regular),
            ("chat-semibold", chat_semibold_family(), semibold(), semibold_font),
        ] {
            let chain = fonts.families[&fallback].clone();
            fonts.families.insert(family.clone(), chain);
            if let Some(font) = font {
                prepend_font(&mut fonts, id, family, font);
            }
        }
    }
    ctx.set_fonts(fonts);
}

fn load_proportional(family: &str, weight: f32) -> Option<egui::FontData> {
    if family.eq_ignore_ascii_case("Inter") {
        Some(variable_font(INTER, weight))
    } else if family.eq_ignore_ascii_case(DEFAULT_UI_FONT) {
        Some(variable_font(OPEN_SANS, weight))
    } else {
        system_fonts::load(family, weight, false)
    }
}

fn prepend_font(fonts: &mut egui::FontDefinitions, id: &str, family: egui::FontFamily, font: egui::FontData) {
    fonts.font_data.insert(id.into(), std::sync::Arc::new(font));
    fonts.families.entry(family).or_default().insert(0, id.into());
}

fn fonts_with_system_fallbacks() -> egui::FontDefinitions {
    let listing = std::process::Command::new("fc-list")
        .args([":", "file", "family", "style"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    // No fontconfig, as on Windows and macOS: the font folders are searched by file name instead.
    let files = if listing.is_empty() { font_files() } else { Vec::new() };
    let mut candidates: Vec<(&str, Option<String>)> = if listing.is_empty() {
        vec![
            ("nerd", find_font_file(&files, "nerdfont")),
            ("dejavu-mono", find_font_file(&files, "dejavusansmono")),
        ]
    } else {
        vec![
            ("nerd", find_font(&listing, &["Nerd Font", " NF"])),
            ("dejavu-mono", find_font(&listing, &["DejaVu Sans Mono"])),
        ]
    };
    for script in SCRIPT_FALLBACKS.iter().filter(|script| script.name != CJK_FONT_ID) {
        candidates.push((script.name, script_candidate(script, &listing, &files)));
    }

    let mut fonts = font_definitions();
    for (name, path) in candidates {
        let Some(path) = path else { continue };
        let Ok(bytes) = std::fs::read(&path) else { continue };
        if let Err(err) = readable_font(&bytes) {
            tracing::warn!("fallback font {path} can't be read ({err}); left out");
            continue;
        }
        tracing::info!("fallback font {name}: {path}");
        fonts
            .font_data
            .insert(name.into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        for family in [
            egui::FontFamily::Monospace,
            egui::FontFamily::Proportional,
            medium(),
            semibold(),
        ] {
            fonts.families.entry(family).or_default().push(name.into());
        }
    }
    finish_font_families(&mut fonts);
    fonts
}

/// The first candidate file of a script fallback: by fontconfig family on fontconfig platforms,
/// by file name in the font folders elsewhere (no fontconfig, as on Windows and macOS).
fn script_candidate(script: &ScriptFont, listing: &str, files: &[std::path::PathBuf]) -> Option<String> {
    if listing.is_empty() {
        script.files.iter().find_map(|needle| find_font_file(files, needle))
    } else {
        find_font(listing, script.families)
    }
}

/// The CJK fallback font: the file is 15-20 MB resident for the whole run, so it loads only when
/// [`Settings::cjk_fallback`](crate::settings::Settings::cjk_fallback) asks for it. One parse is
/// shared through an `Arc` no matter how often the fonts are re-installed afterwards.
fn cjk_font() -> Option<std::sync::Arc<egui::FontData>> {
    static FONT: std::sync::OnceLock<Option<std::sync::Arc<egui::FontData>>> = std::sync::OnceLock::new();
    FONT.get_or_init(|| {
        let script = SCRIPT_FALLBACKS.iter().find(|script| script.name == CJK_FONT_ID)?;
        let listing = std::process::Command::new("fc-list")
            .args([":", "file", "family", "style"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        let files = if listing.is_empty() { font_files() } else { Vec::new() };
        let path = script_candidate(script, &listing, &files)?;
        let Ok(bytes) = std::fs::read(&path) else { return None };
        if let Err(err) = readable_font(&bytes) {
            tracing::warn!("fallback font {path} can't be read ({err}); left out");
            return None;
        }
        tracing::info!("fallback font {}: {path}", script.name);
        Some(std::sync::Arc::new(egui::FontData::from_owned(bytes)))
    })
    .clone()
}

/// Whether egui can use `bytes` as a font. It panics on one it can't parse, and a fallback font is
/// whatever the system has: a damaged or unsupported file is skipped instead of crashing the app
/// on every start. egui reads fonts with skrifa, so the same check is made here first.
fn readable_font(bytes: &[u8]) -> Result<(), skrifa::raw::ReadError> {
    skrifa::FontRef::from_index(bytes, 0).map(|_| ())
}

/// The first regular-weight font file in an `fc-list` listing whose family contains one of `families`.
fn find_font(listing: &str, families: &[&str]) -> Option<String> {
    families.iter().find_map(|family| {
        let mut files: Vec<&str> = listing
            .lines()
            .filter(|l| l.contains(family) && (l.contains("style=Regular") || l.contains("style=Book")))
            .filter_map(|l| l.split(": ").next())
            .filter(|f| f.ends_with(".ttf") || f.ends_with(".otf") || f.ends_with(".ttc"))
            .collect();
        files.sort();
        files.first().map(|f| f.to_string())
    })
}

/// Font files in the system and user font folders of platforms without fontconfig.
fn font_files() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;

    let mut folders = Vec::new();
    if cfg!(windows) {
        let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
        folders.push(std::path::PathBuf::from(windir).join("Fonts"));
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            folders.push(
                std::path::PathBuf::from(local)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Fonts"),
            );
        }
    } else if cfg!(target_os = "macos") {
        folders.push("/System/Library/Fonts".into());
        folders.push("/Library/Fonts".into());
        if let Some(home) = dirs::home_dir() {
            folders.push(home.join("Library").join("Fonts"));
        }
    }
    if cfg!(target_os = "linux") {
        folders.extend([
            PathBuf::from("/usr/share/fonts"),
            PathBuf::from("/usr/local/share/fonts"),
        ]);
        if let Some(data) = dirs::data_dir() {
            folders.push(data.join("fonts"));
        }
        if let Some(home) = dirs::home_dir() {
            folders.push(home.join(".fonts"));
        }
    }

    let mut paths = Vec::new();
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(entry.path());
            } else {
                paths.push(entry.path());
            }
        }
    }
    paths
}

/// The first regular-weight .ttf, .otf or .ttc file whose name, lowercased without spaces, dashes or
/// underscores, contains `needle`.
fn find_font_file(files: &[std::path::PathBuf], needle: &str) -> Option<String> {
    const STYLES: &[&str] = &[
        "bold", "italic", "oblique", "light", "thin", "medium", "semi", "extra", "black",
    ];
    let mut found: Vec<String> = files
        .iter()
        .filter(|f| {
            f.extension().is_some_and(|e| {
                e.eq_ignore_ascii_case("ttf") || e.eq_ignore_ascii_case("otf") || e.eq_ignore_ascii_case("ttc")
            })
        })
        .filter(|f| {
            let name: String = f
                .file_stem()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default()
                .chars()
                .filter(|c| !matches!(c, ' ' | '-' | '_'))
                .collect();
            name.contains(needle) && !STYLES.iter().any(|s| name.contains(s))
        })
        .map(|f| f.to_string_lossy().into_owned())
        .collect();
    found.sort();
    found.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fonts_egui_can_parse_are_used_as_fallbacks() {
        assert!(readable_font(include_bytes!("../assets/fonts/Inter.ttf")).is_ok());
        assert!(readable_font(b"not a font at all").is_err());
        assert!(readable_font(&[]).is_err());
    }

    /// The CJK font holds 15-20 MB for the whole run, so the base definitions never carry it:
    /// it joins only when [`cjk_font`] is asked for by the setting.
    #[test]
    fn base_fallbacks_never_load_cjk() {
        let fonts = fonts_with_system_fallbacks();
        assert!(!fonts.font_data.contains_key(CJK_FONT_ID));
    }

    #[test]
    fn the_cjk_candidate_resolves_from_an_fc_list_listing() {
        let listing = "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc: Noto Sans CJK:style=Regular\n\
                       /usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf: DejaVu Sans Mono:style=Book\n";
        let script = SCRIPT_FALLBACKS
            .iter()
            .find(|script| script.name == CJK_FONT_ID)
            .unwrap();
        assert_eq!(
            script_candidate(script, listing, &[]).as_deref(),
            Some("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc")
        );
        // A listing without the family leaves the fallback out instead of guessing.
        assert_eq!(script_candidate(script, "nothing relevant here\n", &[]), None);
    }

    #[test]
    fn scroll_bars_stay_thin_at_rest_but_grab_wide_on_hover() {
        let ctx = egui::Context::default();
        apply(&ctx, &THEMES[0]);
        let scroll = ctx.global_style().spacing.scroll;
        assert!(scroll.floating, "scroll bars float over the content");
        assert_eq!(scroll.floating_width, SCROLL_BAR_WIDTH, "thin at rest");
        assert_eq!(
            scroll.bar_width, SCROLL_BAR_HOVER_WIDTH,
            "the hover strip is the hit zone, so it must stay grabbable"
        );
    }

    #[test]
    fn font_files_match_by_name_and_skip_other_weights() {
        let files: Vec<std::path::PathBuf> = [
            "Fonts/JetBrainsMonoNerdFont-Bold.ttf",
            "Fonts/JetBrainsMonoNerdFont-Regular.ttf",
            "Fonts/DejaVuSansMono.ttf",
            "Fonts/DejaVuSansMono-Oblique.ttf",
            "Fonts/arial.ttf",
        ]
        .iter()
        .map(Into::into)
        .collect();
        assert_eq!(
            find_font_file(&files, "nerdfont").as_deref(),
            Some("Fonts/JetBrainsMonoNerdFont-Regular.ttf")
        );
        assert_eq!(
            find_font_file(&files, "dejavusansmono").as_deref(),
            Some("Fonts/DejaVuSansMono.ttf")
        );
        assert_eq!(find_font_file(&files, "firacode"), None);
    }

    #[test]
    fn font_settings_list_names_like_vs_code() {
        assert_eq!(
            font_list(" 'JetBrains Mono', \"Fira Code\" ,monospace,, "),
            ["JetBrains Mono", "Fira Code", "monospace"]
        );
        assert!(font_list("  ").is_empty());
        assert!(font_installed("roboto mono"));
        assert!(font_installed("Hack"));
        assert!(!font_installed("No Such Font Anywhere"));
    }

    #[test]
    fn theme_ids_are_unique_and_old_settings_map() {
        let mut ids: Vec<&str> = THEMES.iter().map(|t| t.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), THEMES.len());
        assert_eq!(theme("Dark").id, "kaleido-dark");
        assert_eq!(theme("Light").id, "kaleido-light");
        assert_eq!(theme("no-such-theme").id, "kaleido-dark");
        assert_eq!(theme("nord").name, "Nord");
    }

    #[test]
    fn text_stands_out_from_background() {
        // Rough luminance contrast check so a typo in a palette cannot make text unreadable.
        let lum = |c: Color32| 0.2126 * f32::from(c.r()) + 0.7152 * f32::from(c.g()) + 0.0722 * f32::from(c.b());
        for t in THEMES {
            let p = t.palette;
            assert!((lum(p.text) - lum(p.bg)).abs() > 90.0, "{}: text vs bg", t.name);
            assert_eq!(t.dark, lum(p.bg) < 128.0, "{}: dark flag", t.name);
        }
    }

    #[test]
    fn button_labels_are_readable_on_every_theme() {
        for t in THEMES {
            let p = &t.palette;
            let primary = p.solid(p.accent, p.on_accent);
            assert!(contrast(primary, p.on_accent) >= 4.5, "{}: primary button", t.name);
            let danger = p.solid(p.error, Color32::WHITE);
            assert!(contrast(danger, Color32::WHITE) >= 4.5, "{}: danger button", t.name);
            assert_eq!(p.is_dark(), t.dark, "{}: is_dark", t.name);
        }
    }

    #[test]
    fn avatar_labels_tell_a_project_s_clusters_apart() {
        // Same project, different environment: the environment is what changes, so it is what the
        // avatar shows instead of the identical `GT` both words give.
        assert_eq!(avatar_label("GKE TAGTHAi DEV"), "DEV");
        assert_eq!(avatar_label("GKE TAGTHAi PRD"), "PRD");
        assert_eq!(avatar_label("GKE TAGTHAi UAT"), "UAT");
        // GKE's own context naming works too, with the environment in the middle.
        assert_eq!(
            avatar_label("gke_tagthai-dev_asia-southeast1_tagthai-dev-standard-istio-cluster"),
            "DEV"
        );
        assert_eq!(
            avatar_label("gke_tagthai-prod_asia-southeast1_tagthai-prod-standard-istio-cluster"),
            "PRO"
        );
        // A name with no environment word keeps its initials.
        assert_eq!(avatar_label("staging-mirror"), "SM");
        // `gke-prod-asia` has two words of its own, so the environment is what it shows.
        assert_eq!(avatar_label("gke-prod-asia"), "PRO");
        // One of several dev clusters is told apart by its own words, not by the environment.
        assert_eq!(avatar_label("dev-1"), "D1");
        assert_eq!(avatar_label("qa-1"), "Q1");
        // A cluster named for itself isn't mistaken for an environment of another name.
        assert_eq!(avatar_label("dev"), "DE");
        assert_eq!(avatar_label("production"), "PR");
        // The last environment word wins, so `dev` beside `prd` doesn't hide `prd`.
        assert_eq!(avatar_label("dev-to-prd-migration"), "PRD");
        assert_eq!(avatar_label(""), "");
    }

    #[test]
    fn initials_fall_back_to_two_letters_of_one_word() {
        assert_eq!(initials("gke-prod-asia"), "GP");
        assert_eq!(initials("prod"), "PR");
        assert_eq!(initials(""), "");
    }

    #[test]
    fn contrast_matches_wcag() {
        assert!((contrast(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 0.01);
        assert!((contrast(Color32::WHITE, Color32::WHITE) - 1.0).abs() < 0.01);
    }

    #[test]
    fn the_interface_font_comes_in_three_weights() {
        let fonts = font_definitions();
        for family in [egui::FontFamily::Proportional, medium(), semibold()] {
            let chain = &fonts.families[&family];
            assert!(
                chain[0].starts_with("open-sans"),
                "{family:?} starts with Open Sans: {chain:?}"
            );
            assert!(
                chain.len() > 1,
                "{family:?} keeps egui's fonts behind Open Sans for symbols"
            );
        }
        // Each weight is Open Sans at its own point on the weight axis (the UI snapshots render them).
        let weights: Vec<String> = ["open-sans", "open-sans-medium", "open-sans-semibold"]
            .iter()
            .map(|name| format!("{:?}", fonts.font_data[*name].tweak.coords))
            .collect();
        assert!(
            weights[0].contains("400") && weights[1].contains("500") && weights[2].contains("600"),
            "{weights:?}"
        );
    }
}
