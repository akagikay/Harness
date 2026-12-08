//! Shared, zero-dependency UI infrastructure portable across the Web frontend
//! (`src/web/static/*`) and the native `wgpu` desktop workspace (`src/wgpu_workspace.rs`).
//!
//! Keeps color palettes, layout metrics, starter prompts, markdown block parsing,
//! verbosity modes, inspector tabs, and UI action intents in ONE pure-Rust crate
//! module so both Web and native WGPU surfaces remain visually synchronized without
//! duplicating constants or bundling Chromium/Electron.

use serde::{Deserialize, Serialize};

/// Canonical RGBA color helper (`[r, g, b, a]`).
pub type Rgba = [u8; 4];
/// Canonical RGB color helper (`[r, g, b]`).
pub type Rgb = [u8; 3];

/// Single source of truth for the Harness dark theme (`src/web/static/style.css` `:root`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeTokens {
    pub bg_base: Rgb,
    pub bg_sidebar: Rgb,
    pub bg_nav: Rgb,
    pub bg_card: Rgb,
    pub bg_card_hover: Rgb,
    pub bg_input: Rgb,
    pub bg_elevated: Rgb,
    pub bg_inspector: Rgb,

    pub border_subtle: Rgba,
    pub border_card: Rgba,
    pub border_focus: Rgba,
    pub border_hover: Rgba,

    pub text_primary: Rgb,
    pub text_secondary: Rgb,
    pub text_muted: Rgb,
    pub text_dim: Rgb,
    pub text_dark: Rgb,

    pub accent_blue: Rgb,
    pub accent_cyan: Rgb,
    pub accent_purple: Rgb,
    pub accent_green: Rgb,
    pub accent_amber: Rgb,
    pub accent_red: Rgb,
}

impl ThemeTokens {
    pub const DARK: Self = Self {
        bg_base: [0x09, 0x0a, 0x0e],       // --bg-base: #090a0e
        bg_sidebar: [0x0d, 0x0e, 0x13],    // --bg-sidebar: #0d0e13
        bg_nav: [0x0b, 0x0c, 0x11],        // --bg-nav: #0b0c11
        bg_card: [0x12, 0x13, 0x1a],       // --bg-card: #12131a
        bg_card_hover: [0x17, 0x19, 0x23], // --bg-card-hover: #171923
        bg_input: [0x13, 0x14, 0x1c],      // --bg-input: #13141c
        bg_elevated: [0x19, 0x1b, 0x25],   // --bg-elevated: #191b25
        bg_inspector: [0x0d, 0x0e, 0x14],  // --bg-inspector: #0d0e14

        border_subtle: [0xff, 0xff, 0xff, 17], // rgba(255,255,255,0.065)
        border_card: [0xff, 0xff, 0xff, 24],   // rgba(255,255,255,0.095)
        border_focus: [0x60, 0xa5, 0xfa, 115], // rgba(96,165,250,0.45)
        border_hover: [0xff, 0xff, 0xff, 41],  // rgba(255,255,255,0.16)

        text_primary: [0xec, 0xee, 0xf2],   // --text-primary: #eceef2
        text_secondary: [0xa1, 0xa6, 0xb4], // --text-secondary: #a1a6b4
        text_muted: [0x9a, 0xa0, 0xb0],     // --text-muted: #9aa0b0
        text_dim: [0x7c, 0x82, 0x90],       // --text-dim: #7c8290
        text_dark: [0x09, 0x0a, 0x0e],

        accent_blue: [0x3b, 0x82, 0xf6],   // --accent-blue: #3b82f6
        accent_cyan: [0x06, 0xb6, 0xd4],   // --accent-cyan: #06b6d4
        accent_purple: [0x8b, 0x5c, 0xf6], // --accent-purple: #8b5cf6
        accent_green: [0x10, 0xb9, 0x81],  // --accent-green: #10b981
        accent_amber: [0xf5, 0x9e, 0x0b],  // --accent-amber: #f59e0b
        accent_red: [0xef, 0x44, 0x44],    // --accent-red: #ef4444
    };

    #[inline]
    pub const fn rgba(rgb: Rgb, a: u8) -> Rgba {
        [rgb[0], rgb[1], rgb[2], a]
    }

    /// The single source of truth for the Harness light theme.
    ///
    /// This is the reason `ThemeTokens` is a struct of named colours rather than
    /// a bag of hexes: the second theme is a second constant, not a second
    /// codebase. The class name `dark-theme` on `<body>` has been the only theme
    /// rule since wave 1, which implied a light sibling that was never built.
    ///
    /// The accents are DARKER than the dark theme's, not the same. On a white
    /// surface the same blue is roughly half the contrast, and an accent you can
    /// read is not an accent you squint at.
    pub const LIGHT: Self = Self {
        bg_base: [0xf7, 0xf8, 0xfa],       // --bg-base: #f7f8fa
        bg_sidebar: [0xff, 0xff, 0xff],    // --bg-sidebar: #ffffff
        bg_nav: [0xee, 0xf0, 0xf4],        // --bg-nav: #eef0f4
        bg_card: [0xff, 0xff, 0xff],       // --bg-card: #ffffff
        bg_card_hover: [0xf1, 0xf3, 0xf6], // --bg-card-hover: #f1f3f6
        bg_input: [0xff, 0xff, 0xff],      // --bg-input: #ffffff
        bg_elevated: [0xff, 0xff, 0xff],   // --bg-elevated: #ffffff
        bg_inspector: [0xf2, 0xf4, 0xf7],  // --bg-inspector: #f2f4f7

        border_subtle: [0x0f, 0x12, 0x18, 13], // rgba(15,18,24,0.05)
        border_card: [0x0f, 0x12, 0x18, 22],   // rgba(15,18,24,0.09)
        border_focus: [0x37, 0x99, 0xeb, 128], // rgba(55,153,235,0.5)
        border_hover: [0x0f, 0x12, 0x18, 44],  // rgba(15,18,24,0.17)

        text_primary: [0x0f, 0x12, 0x18],   // --text-primary: #0f1218
        text_secondary: [0x4a, 0x51, 0x60], // --text-secondary: #4a5160
        text_muted: [0x5a, 0x61, 0x70],     // --text-muted: #5a6170
        text_dim: [0x6b, 0x72, 0x80],      // --text-dim: #6b7280
        // Ink for text sitting ON an accent fill. In the dark theme that is the
        // near-black base; on a light theme it is white, because the accent fills
        // stay saturated.
        text_dark: [0xff, 0xff, 0xff],

        accent_blue: [0x25, 0x63, 0xeb],   // --accent-blue: #2563eb
        accent_cyan: [0x08, 0x91, 0xb2],   // --accent-cyan: #0891b2
        accent_purple: [0x7c, 0x3a, 0xed], // --accent-purple: #7c3aed
        accent_green: [0x05, 0x96, 0x69],  // --accent-green: #059669
        accent_amber: [0xb4, 0x53, 0x09],  // --accent-amber: #b45309
        accent_red: [0xdc, 0x26, 0x26],    // --accent-red: #dc2626
    };

    /// Pick a theme by the name the config carries.
    ///
    /// `None` and unknown both answer `DARK`: dark is what every existing
    /// install is using, so an absent key must not silently re-theme anyone.
    pub fn by_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "light" | "day" => Self::LIGHT,
            _ => Self::DARK,
        }
    }

    /// The canonical name of this theme, for writing back to the config.
    pub fn name(&self) -> &'static str {
        if *self == Self::LIGHT {
            "light"
        } else {
            "dark"
        }
    }

    /// The other theme, for a toggle control.
    pub fn toggled(&self) -> Self {
        if *self == Self::LIGHT {
            Self::DARK
        } else {
            Self::LIGHT
        }
    }

    pub fn hex(rgb: Rgb) -> String {
        format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
    }

    /// Generate canonical `:root` CSS variables for the Web UI bridge.
    pub fn to_css_variables(&self) -> String {
        format!(
            "--bg-base: {}; --bg-sidebar: {}; --bg-nav: {}; --bg-card: {}; \
             --bg-card-hover: {}; --bg-input: {}; --bg-elevated: {}; --bg-inspector: {}; \
             --text-primary: {}; --text-secondary: {}; --text-muted: {}; --text-dim: {}; \
             --accent-blue: {}; --accent-cyan: {}; --accent-purple: {}; \
             --accent-green: {}; --accent-amber: {}; --accent-red: {};",
            Self::hex(self.bg_base),
            Self::hex(self.bg_sidebar),
            Self::hex(self.bg_nav),
            Self::hex(self.bg_card),
            Self::hex(self.bg_card_hover),
            Self::hex(self.bg_input),
            Self::hex(self.bg_elevated),
            Self::hex(self.bg_inspector),
            Self::hex(self.text_primary),
            Self::hex(self.text_secondary),
            Self::hex(self.text_muted),
            Self::hex(self.text_dim),
            Self::hex(self.accent_blue),
            Self::hex(self.accent_cyan),
            Self::hex(self.accent_purple),
            Self::hex(self.accent_green),
            Self::hex(self.accent_amber),
            Self::hex(self.accent_red),
        )
    }
}

/// Shared layout geometry matching `src/web/static/style.css`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LayoutSpec {
    pub sidebar_w: f32,
    pub inspector_w: f32,
    pub top_nav_h: f32,
    pub goal_banner_h: f32,
    pub stream_max_w: f32,
    pub composer_max_w: f32,
    pub radius_sm: f32,
    pub radius_md: f32,
    pub radius_lg: f32,
    pub radius_xl: f32,
}

impl LayoutSpec {
    pub const WEB_PARITY: Self = Self {
        sidebar_w: 264.0,
        inspector_w: 336.0,
        top_nav_h: 48.0,
        goal_banner_h: 34.0,
        stream_max_w: 820.0,
        composer_max_w: 820.0,
        radius_sm: 6.0,
        radius_md: 10.0,
        radius_lg: 14.0,
        radius_xl: 18.0,
    };
}

/// Starter card definition shared between the Web welcome canvas and native WGPU surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StarterPromptSpec {
    pub tag: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub prompt: &'static str,
}

pub const STARTER_PROMPTS: [StarterPromptSpec; 4] = [
    StarterPromptSpec {
        tag: "SYS",
        title: "Workspace & System Audit",
        subtitle: "Inspect host telemetry, memory & repo layout",
        prompt: "Check host telemetry, memory usage, and inspect the workspace structure.",
    },
    StarterPromptSpec {
        tag: "SWM",
        title: "Multi-Agent Swarm Review",
        subtitle: "Spawn parallel reviewers and summarize",
        prompt: "Spawn parallel subagents to review the codebase architecture and create a summary artifact.",
    },
    StarterPromptSpec {
        tag: "WEB",
        title: "Browser UI Inspection",
        subtitle: "Audit rendered DOM, layout, and console",
        prompt: "Use browser_ui to open http://localhost:3000, take a screenshot, and check for console errors or DOM issues.",
    },
    StarterPromptSpec {
        tag: "SRC",
        title: "Live Web Research",
        subtitle: "Search external docs and synthesize key points",
        prompt: "Search the web for the latest Rust engineering updates and summarize key highlights.",
    },
];

/// Provider preset catalog shared between Web UI and native WGPU Add Provider flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProviderPresetSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str, // "popular" | "local" | "custom"
    pub badge: &'static str,
    pub api_base: &'static str,
    pub default_model: &'static str,
    pub requires_key: bool,
    pub key_placeholder: &'static str,
}

/// Ordered catalog: Popular Cloud, Local (No Key Needed), and Custom OpenAI-Compatible.
pub const PROVIDER_CATALOG: [ProviderPresetSpec; 16] = [
    ProviderPresetSpec {
        id: "openai",
        name: "OpenAI",
        category: "popular",
        badge: "OpenAI",
        api_base: "https://api.openai.com/v1",
        default_model: "gpt-4o",
        requires_key: true,
        key_placeholder: "sk-...",
    },
    ProviderPresetSpec {
        id: "anthropic",
        name: "Anthropic",
        category: "popular",
        badge: "Claude",
        api_base: "https://api.anthropic.com/v1",
        default_model: "claude-sonnet-4-20250514",
        requires_key: true,
        key_placeholder: "sk-ant-...",
    },
    ProviderPresetSpec {
        id: "google",
        name: "Google Gemini",
        category: "popular",
        badge: "Gemini",
        api_base: "https://generativelanguage.googleapis.com/v1beta/openai",
        default_model: "gemini-2.5-flash",
        requires_key: true,
        key_placeholder: "AIza...",
    },
    ProviderPresetSpec {
        id: "deepseek",
        name: "DeepSeek",
        category: "popular",
        badge: "DeepSeek",
        api_base: "https://api.deepseek.com/v1",
        default_model: "deepseek-chat",
        requires_key: true,
        key_placeholder: "sk-...",
    },
    ProviderPresetSpec {
        id: "openrouter",
        name: "OpenRouter",
        category: "popular",
        badge: "Router",
        api_base: "https://openrouter.ai/api/v1",
        default_model: "deepseek/deepseek-r1",
        requires_key: true,
        key_placeholder: "sk-or-v1-...",
    },
    ProviderPresetSpec {
        id: "groq",
        name: "Groq",
        category: "popular",
        badge: "Groq",
        api_base: "https://api.groq.com/openai/v1",
        default_model: "llama-3.3-70b-versatile",
        requires_key: true,
        key_placeholder: "gsk_...",
    },
    ProviderPresetSpec {
        id: "mistral",
        name: "Mistral AI",
        category: "popular",
        badge: "Mistral",
        api_base: "https://api.mistral.ai/v1",
        default_model: "mistral-large-latest",
        requires_key: true,
        key_placeholder: "API key...",
    },
    ProviderPresetSpec {
        id: "xai",
        name: "xAI (Grok)",
        category: "popular",
        badge: "xAI",
        api_base: "https://api.x.ai/v1",
        default_model: "grok-3",
        requires_key: true,
        key_placeholder: "xai-...",
    },
    ProviderPresetSpec {
        id: "nvidia",
        name: "NVIDIA NIM",
        category: "popular",
        badge: "Nvidia",
        api_base: "https://integrate.api.nvidia.com/v1",
        default_model: "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning",
        requires_key: true,
        key_placeholder: "nvapi-...",
    },
    ProviderPresetSpec {
        id: "together",
        name: "Together AI",
        category: "popular",
        badge: "Together",
        api_base: "https://api.together.xyz/v1",
        default_model: "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        requires_key: true,
        key_placeholder: "API key...",
    },
    ProviderPresetSpec {
        id: "fireworks",
        name: "Fireworks AI",
        category: "popular",
        badge: "Fireworks",
        api_base: "https://api.fireworks.ai/inference/v1",
        default_model: "accounts/fireworks/models/deepseek-v3",
        requires_key: true,
        key_placeholder: "fw_...",
    },
    ProviderPresetSpec {
        id: "github-copilot",
        name: "GitHub Models",
        category: "popular",
        badge: "GitHub",
        api_base: "https://models.inference.ai.azure.com",
        default_model: "gpt-4o",
        requires_key: true,
        key_placeholder: "ghp_...",
    },
    ProviderPresetSpec {
        id: "ollama",
        name: "Ollama (Local)",
        category: "local",
        badge: "Local",
        api_base: "http://localhost:11434/v1",
        default_model: "qwen2.5-coder:14b",
        requires_key: false,
        key_placeholder: "Optional for local Ollama",
    },
    ProviderPresetSpec {
        id: "lm-studio",
        name: "LM Studio (Local)",
        category: "local",
        badge: "Local",
        api_base: "http://localhost:1234/v1",
        default_model: "local-model",
        requires_key: false,
        key_placeholder: "Optional for LM Studio",
    },
    ProviderPresetSpec {
        id: "vllm",
        name: "vLLM / SGLang (Local)",
        category: "local",
        badge: "Local",
        api_base: "http://localhost:8000/v1",
        default_model: "default",
        requires_key: false,
        key_placeholder: "Optional for local server",
    },
    ProviderPresetSpec {
        id: "custom-openai",
        name: "Custom OpenAI Compatible",
        category: "custom",
        badge: "Custom",
        api_base: "https://api.example.com/v1",
        default_model: "",
        requires_key: true,
        key_placeholder: "sk-... (optional for localhost)",
    },
];

/// Right inspector drawer tabs shared between Web and WGPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectorTab {
    Swarm,
    Files,
    Tools,
}

impl InspectorTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::Swarm => "Swarm",
            Self::Files => "Files",
            Self::Tools => "Tools",
        }
    }
}

/// Modal / overlay states portable across frontends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayKind {
    None,
    CommandPalette,
    Settings,
    Providers,
    Automations,
    ModelPicker,
    Skills,
    /// Renaming a conversation: one text field and two buttons. Reuses the
    /// existing modal machinery (scrim, backdrop click, Escape, key swallow).
    RenameSession,
    /// Confirming a deletion. Deletion is unrecoverable in this codebase, so
    /// every exit that is not the confirm button must cancel.
    ConfirmDeleteSession,
}

/// Typography role used by cross-surface renderers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontKind {
    Sans,
    Mono,
}

/// Lightweight parsed Markdown block for clean zero-DOM streaming rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading { level: u8, text: String },
    Bullet { text: String },
    CodeBlock { lang: String, lines: Vec<String> },
    Paragraph { text: String },
    Rule,
}

/// Strip common inline markdown punctuation (`**bold**`, `__text__`) while preserving
/// inline `` `code` `` delimiters concisely for plain/styled renderers.
pub fn clean_inline_markdown(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if i + 1 < chars.len()
            && ((chars[i] == '*' && chars[i + 1] == '*')
                || (chars[i] == '_' && chars[i + 1] == '_'))
        {
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Parse streaming Markdown text into compact, render-ready blocks (`Heading`,
/// `CodeBlock`, `Bullet`, `Rule`, `Paragraph`). Handles unclosed trailing fences
/// gracefully during live token streaming.
pub fn parse_markdown_blocks(input: &str) -> Vec<MarkdownBlock> {
    let normalized = input.replace("\r\n", "\n");
    let mut blocks: Vec<MarkdownBlock> = Vec::new();
    let mut para_buf: Vec<String> = Vec::new();
    let mut in_code = false;
    let mut code_lang = String::new();
    let mut code_lines: Vec<String> = Vec::new();

    let flush_para = |buf: &mut Vec<String>, out: &mut Vec<MarkdownBlock>| {
        if !buf.is_empty() {
            out.push(MarkdownBlock::Paragraph {
                text: clean_inline_markdown(&buf.join(" ")),
            });
            buf.clear();
        }
    };

    for raw_line in normalized.lines() {
        let trimmed = raw_line.trim();
        if let Some(fence) = trimmed.strip_prefix("```") {
            if in_code {
                blocks.push(MarkdownBlock::CodeBlock {
                    lang: std::mem::take(&mut code_lang),
                    lines: std::mem::take(&mut code_lines),
                });
                in_code = false;
            } else {
                flush_para(&mut para_buf, &mut blocks);
                in_code = true;
                code_lang = fence.trim().to_string();
                code_lines.clear();
            }
            continue;
        }

        if in_code {
            code_lines.push(raw_line.to_string());
            continue;
        }

        if trimmed.is_empty() {
            flush_para(&mut para_buf, &mut blocks);
            continue;
        }

        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Rule);
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("### ") {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Heading {
                level: 3,
                text: clean_inline_markdown(rest.trim()),
            });
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("## ") {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Heading {
                level: 2,
                text: clean_inline_markdown(rest.trim()),
            });
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Heading {
                level: 1,
                text: clean_inline_markdown(rest.trim()),
            });
            continue;
        }

        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("• "))
        {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Bullet {
                text: clean_inline_markdown(rest.trim()),
            });
            continue;
        }

        para_buf.push(trimmed.to_string());
    }

    if in_code {
        blocks.push(MarkdownBlock::CodeBlock {
            lang: code_lang,
            lines: code_lines,
        });
    }
    flush_para(&mut para_buf, &mut blocks);
    blocks
}

/// Serializable UI metadata bundle exposed on `/api/ui/tokens` and shared directly
/// with the WGPU desktop surface.
#[derive(Debug, Clone, Serialize)]
pub struct UiManifest {
    pub theme: ThemeTokens,
    pub layout: LayoutSpec,
    pub starter_prompts: Vec<StarterPromptSpec>,
    pub provider_catalog: Vec<ProviderPresetSpec>,
}

impl UiManifest {
    pub fn current() -> Self {
        Self {
            theme: ThemeTokens::DARK,
            layout: LayoutSpec::WEB_PARITY,
            starter_prompts: STARTER_PROMPTS.to_vec(),
            provider_catalog: PROVIDER_CATALOG.to_vec(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_theme_tokens_match_web_style_css_exactly() {
        let css = include_str!("web/static/style.css");
        let t = ThemeTokens::DARK;
        for (var, rgb) in [
            ("--bg-base", t.bg_base),
            ("--bg-sidebar", t.bg_sidebar),
            ("--bg-nav", t.bg_nav),
            ("--bg-card", t.bg_card),
            ("--bg-card-hover", t.bg_card_hover),
            ("--bg-input", t.bg_input),
            ("--bg-elevated", t.bg_elevated),
            ("--bg-inspector", t.bg_inspector),
            ("--text-primary", t.text_primary),
            ("--text-secondary", t.text_secondary),
            ("--text-muted", t.text_muted),
            ("--text-dim", t.text_dim),
            ("--accent-blue", t.accent_blue),
            ("--accent-cyan", t.accent_cyan),
            ("--accent-purple", t.accent_purple),
            ("--accent-green", t.accent_green),
            ("--accent-amber", t.accent_amber),
            ("--accent-red", t.accent_red),
        ] {
            let needle = format!("{var}: {};", ThemeTokens::hex(rgb));
            assert!(
                css.contains(&needle),
                "Web style.css drifted from ThemeTokens::DARK for `{needle}`"
            );
        }
    }

    /// The light theme has the same parity guarantee.
    ///
    /// This is the reason `ThemeTokens` is a struct of named colours: the second
    /// theme is a second constant pinned to a second CSS block, and the two are
    /// checked the same way. Without this test the light palette in Rust would
    /// be free to drift from the one in `style.css`, and the native window would
    /// paint a different "light" than the browser does.
    ///
    /// The scoping is asserted too. `:root[data-theme="light"]` must not be able
    /// to leak into the dark branch, or the default palette would depend on
    /// document structure rather than on the attribute.
    #[test]
    fn light_theme_tokens_match_web_style_css_and_cannot_leak() {
        let css = include_str!("web/static/style.css");
        let t = ThemeTokens::LIGHT;
        // The light block, SLICED to its closing brace. Asserting over
        // "everything after the block opens" is what let the first version of
        // this conversion hide a real bug: the light declarations were appended
        // AFTER the closing brace, where CSS ignores a bare declaration
        // entirely, so light mode silently kept the dark values while every
        // assertion here passed. A block is between its braces, not after them.
        let open = css
            .find(":root[data-theme=\"light\"] {")
            .expect("style.css declares :root[data-theme=\"light\"] {");
        let close = css[open..]
            .find("\n}")
            .map(|i| open + i)
            .expect("the light block closes");
        let light_block = &css[open..close];
        for (var, rgb) in [
            ("--bg-base", t.bg_base),
            ("--bg-sidebar", t.bg_sidebar),
            ("--bg-nav", t.bg_nav),
            ("--bg-card", t.bg_card),
            ("--bg-card-hover", t.bg_card_hover),
            ("--bg-input", t.bg_input),
            ("--bg-elevated", t.bg_elevated),
            ("--bg-inspector", t.bg_inspector),
            ("--text-primary", t.text_primary),
            ("--text-secondary", t.text_secondary),
            ("--text-muted", t.text_muted),
            ("--text-dim", t.text_dim),
            ("--accent-blue", t.accent_blue),
            ("--accent-cyan", t.accent_cyan),
            ("--accent-purple", t.accent_purple),
            ("--accent-green", t.accent_green),
            ("--accent-amber", t.accent_amber),
            ("--accent-red", t.accent_red),
            ("--text-dark", t.text_dark),
        ] {
            let needle = format!("{var}: {};", ThemeTokens::hex(rgb));
            assert!(
                light_block.contains(&needle),
                "Web style.css drifted from ThemeTokens::LIGHT for `{needle}`"
            );
            // And it must NOT be in the default `:root` block, or the light
            // palette would be the dark one.
            let root_block = &css[..css.find(":root {").expect(":root exists") + 200];
            assert!(
                !root_block.contains(&needle),
                "light value {needle} leaked into the default palette"
            );
        }

        // The dark `--text-dark` (ink on an accent fill) stays in the default
        // block, and the light one overrides it - they must differ, or the
        // assertion above is vacuous.
        let dark_needle = format!("--text-dark: {};", ThemeTokens::hex(ThemeTokens::DARK.text_dark));
        assert!(css.contains(&dark_needle), "the dark text-dark is missing");
        assert_ne!(ThemeTokens::DARK.text_dark, ThemeTokens::LIGHT.text_dark);

        // The mechanism the JS uses: `data-theme` on the DOCUMENT ELEMENT.
        assert!(
            css.contains(":root[data-theme=\"light\"]"),
            "the theme switch relies on :root[data-theme=...]"
        );
    }

    /// An unknown theme name answers dark, on both surfaces.
    ///
    /// Re-theming an operator without being asked is not a neutral act, so a
    /// typo must fall back to what they already had rather than to a guess.
    /// No custom-property declaration may live outside a ruleset.
    ///
    /// A bare `--foo: #fff;` between rules is IGNORED by CSS, so a conversion
    /// that puts one there produces a variable that reads perfectly wired up
    /// and silently never applies. That is exactly what happened here once: the
    /// light block's own declarations were appended after its closing brace, and
    /// light mode kept the dark values while the value test - which checked
    /// "after the block opens" - passed. This is the structural half of that
    /// pair: brace balance, per block, for every block in the file.
    #[test]
    fn no_custom_property_is_declared_outside_a_ruleset() {
        let css = include_str!("web/static/style.css");
        let mut depth: i32 = 0;
        let mut in_block_comment = false;
        for (ln, raw) in css.lines().enumerate() {
            let line = raw.trim();
            // Track comments so commented-out markup is not counted.
            if in_block_comment {
                if line.contains("*/") {
                    in_block_comment = false;
                }
                continue;
            }
            if line.starts_with("/*") && !line.contains("*/") {
                in_block_comment = true;
                continue;
            }
            if line.starts_with("/*") {
                continue;
            }
            assert!(
                !line.starts_with("--") || depth > 0,
                "style.css line {} declares a custom property outside any ruleset: {line}",
                ln + 1
            );
            depth += line.matches('{').count() as i32;
            depth -= line.matches('}').count() as i32;
            assert!(depth >= 0, "style.css line {} closes a block that never opened", ln + 1);
        }
        assert_eq!(depth, 0, "style.css ends with {} unclosed blocks", depth);
    }

    #[test]
    fn an_unknown_theme_name_answers_dark() {
        assert_eq!(ThemeTokens::by_name("light"), ThemeTokens::LIGHT);
        assert_eq!(ThemeTokens::by_name("Light"), ThemeTokens::LIGHT);
        assert_eq!(ThemeTokens::by_name("day"), ThemeTokens::LIGHT);
        assert_eq!(ThemeTokens::by_name("dark"), ThemeTokens::DARK);
        assert_eq!(ThemeTokens::by_name(""), ThemeTokens::DARK);
        assert_eq!(ThemeTokens::by_name("midnight"), ThemeTokens::DARK);
        assert_eq!(ThemeTokens::by_name("neon"), ThemeTokens::DARK);
        // Round-tripping through the name is stable.
        assert_eq!(ThemeTokens::DARK.toggled(), ThemeTokens::LIGHT);
        assert_eq!(ThemeTokens::LIGHT.toggled(), ThemeTokens::DARK);
        assert_eq!(ThemeTokens::by_name(ThemeTokens::LIGHT.name()), ThemeTokens::LIGHT);
        assert_eq!(ThemeTokens::by_name(ThemeTokens::DARK.name()), ThemeTokens::DARK);
    }

    #[test]
    fn markdown_block_parser_handles_streaming_and_fenced_code() {
        let md = "## Summary\n\n- Fixed **root** cause\n```rust\nlet x = 1;\n```\n\nDone.";
        let blocks = parse_markdown_blocks(md);
        assert_eq!(blocks.len(), 4);
        assert!(matches!(blocks[0], MarkdownBlock::Heading { level: 2, ref text } if text == "Summary"));
        assert!(matches!(blocks[1], MarkdownBlock::Bullet { ref text } if text == "Fixed root cause"));
        assert!(matches!(blocks[2], MarkdownBlock::CodeBlock { ref lang, ref lines } if lang == "rust" && lines == &["let x = 1;"]));
        assert!(matches!(blocks[3], MarkdownBlock::Paragraph { ref text } if text == "Done."));
    }
}
