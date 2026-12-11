//! Single-width render cache shared by finalized source-backed markdown history cells.

use crate::markdown_render::ListSpacing;
use crate::terminal_hyperlinks::HyperlinkLine;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::sync::Weak;

const MAX_RENDER_CACHE_BYTES: usize = 8 * 1024 * 1024;
const MAX_RENDER_CACHE_CELLS: usize = 64;
type CacheSlot = Mutex<Option<(MarkdownRenderCacheKey, Vec<HyperlinkLine>)>>;

#[derive(Default)]
struct RenderCacheBudget {
    slots: VecDeque<(Weak<CacheSlot>, usize)>,
    bytes: usize,
}

static RENDER_CACHE_BUDGET: OnceLock<Mutex<RenderCacheBudget>> = OnceLock::new();

#[derive(Debug, Default)]
pub(super) struct MarkdownRenderCache {
    pub(super) cached: Arc<CacheSlot>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct MarkdownRenderCacheKey {
    pub(super) width: u16,
    pub(super) list_spacing: ListSpacing,
    pub(super) syntax_theme_revision: u64,
    pub(super) terminal_fg: Option<(u8, u8, u8)>,
    pub(super) terminal_bg: Option<(u8, u8, u8)>,
    pub(super) color_level: crate::terminal_palette::StdoutColorLevel,
    pub(super) document_links: bool,
}

impl MarkdownRenderCache {
    /// Return lines cached for this width and terminal render state, rendering on a cache miss.
    ///
    /// Only the most recent entry per cell and a bounded number/size of cells are retained.
    /// Old cells keep their source on disk and are rendered again when revisited.
    pub(super) fn render(
        &self,
        width: u16,
        list_spacing: ListSpacing,
        render: impl FnOnce() -> Vec<HyperlinkLine>,
    ) -> Vec<HyperlinkLine> {
        let key = MarkdownRenderCacheKey {
            width,
            list_spacing,
            syntax_theme_revision: crate::render::highlight::syntax_theme_revision(),
            terminal_fg: crate::terminal_palette::default_fg(),
            terminal_bg: crate::terminal_palette::default_bg(),
            color_level: crate::terminal_palette::stdout_color_level(),
            document_links: crate::markdown_render::preferences::document_links_enabled(),
        };
        let hit = {
            let cached = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
            cached
                .as_ref()
                .filter(|(cached_key, _)| *cached_key == key)
                .map(|(_, lines)| lines.clone())
        };
        let lines = hit.unwrap_or_else(|| {
            let lines = render();
            *self.cached.lock().unwrap_or_else(PoisonError::into_inner) =
                Some((key, lines.clone()));
            lines
        });
        self.retain_within_budget(retained_bytes(&lines));
        lines
    }

    fn retain_within_budget(&self, bytes: usize) {
        let mut budget = RENDER_CACHE_BUDGET
            .get_or_init(|| Mutex::new(RenderCacheBudget::default()))
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let source = Arc::downgrade(&self.cached);
        let mut index = 0;
        while index < budget.slots.len() {
            if budget.slots[index].0.ptr_eq(&source) || budget.slots[index].0.strong_count() == 0 {
                if let Some((_, previous)) = budget.slots.remove(index) {
                    budget.bytes -= previous;
                }
            } else {
                index += 1;
            }
        }
        if bytes <= MAX_RENDER_CACHE_BYTES {
            budget.bytes += bytes;
            budget.slots.push_back((source, bytes));
        } else {
            *self.cached.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
        while budget.bytes > MAX_RENDER_CACHE_BYTES || budget.slots.len() > MAX_RENDER_CACHE_CELLS {
            let Some((slot, bytes)) = budget.slots.pop_front() else {
                break;
            };
            budget.bytes -= bytes;
            if let Some(slot) = slot.upgrade() {
                *slot.lock().unwrap_or_else(PoisonError::into_inner) = None;
            }
        }
    }
}

/// Conservatively charge shared source text again for wrapped fragments. Overcounting can cause
/// extra rendering; undercounting would let hidden provenance retain an unbounded transcript.
fn retained_bytes(lines: &[HyperlinkLine]) -> usize {
    let mut bytes = std::mem::size_of_val(lines);
    for line in lines {
        bytes = bytes.saturating_add(
            line.line.spans.capacity() * std::mem::size_of::<ratatui::text::Span<'static>>(),
        );
        for span in &line.line.spans {
            bytes = bytes.saturating_add(span.content.len());
        }
        for link in &line.hyperlinks {
            bytes = bytes.saturating_add(std::mem::size_of_val(link) + link.destination.len());
        }
        if let Some(source) = &line.source {
            bytes = bytes.saturating_add(source.retained_bytes(0));
        }
    }
    bytes
}
