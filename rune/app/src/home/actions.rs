//! Block actions (`BlockTerminalView.tsx`, `terminal-block-actions`): filter a block's output,
//! copy its command and output, put its command back in the composer, collapse its output.

use super::view::BlockAction;
use crate::app::App;
use crate::ghostty::row_text;
use rune::Tx;

impl App {
    /// Headless scenes: finished blocks in the active terminal, which gets a stand-in shell so
    /// it can own the working directory.
    pub fn fixture_blocks(&mut self, blocks: &[(&str, &[&str], i32)]) {
        let tab_id = self.active_tab().id;
        let cwd = self.cwd.clone();
        let Some(term) = self.terminals.get_mut(&tab_id) else { return };
        term.shell.session = Some(format!("fixture-{tab_id}"));
        // At a marked prompt, so the pane shows blocks rather than the raw grid.
        term.shell.ready = true;
        for (index, (command, lines, exit)) in blocks.iter().enumerate() {
            let rows = lines.iter().map(|line| vec![crate::ghostty::Run {
                text: (*line).to_owned(), col: 0, width: line.chars().count(), fg: None, bg: None, bold: false, italic: false, underline: false,
            }]).collect();
            term.shell.blocks.push(super::blocks::Block {
                id: 9000 + index as u64, command: (*command).to_owned(), cwd: cwd.clone(), started: std::time::Instant::now(),
                elapsed_ms: Some(40 + index as u128 * 310), exit: Some(*exit), lines: rows, background: false, cursor: None, truncated: false,
            });
        }
    }

    /// Filter output: open the block's filter (focused, empty), or close it if it is open.
    pub fn toggle_block_filter(&mut self, tab_id: u64, block_id: u64) {
        let Some(term) = self.terminals.get_mut(&tab_id) else { return };
        term.more = None;
        if term.filter.as_ref().is_some_and(|(id, _)| *id == block_id) {
            self.close_block_filter(tab_id);
            return;
        }
        let mut query = rune::TextEdit::new("");
        query.focused = true;
        term.filter = Some((block_id, query));
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) { tab.draft.focused = false; }
    }

    /// Esc in the filter, or the toolbar toggle: drop the query and give the composer its keys.
    pub fn close_block_filter(&mut self, tab_id: u64) {
        let Some(term) = self.terminals.get_mut(&tab_id) else { return };
        term.filter = None;
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) { tab.draft.focused = true; }
    }

    /// Whether a block filter in the active terminal owns the keyboard.
    pub fn block_filter_focused(&self) -> bool {
        self.terminals.get(&self.active_tab().id).is_some_and(|t| t.filter.as_ref().is_some_and(|(_, q)| q.focused))
    }

    pub fn block_action(&mut self, tab_id: u64, block_id: u64, action: BlockAction, tx: &mut Tx) {
        let Some(term) = self.terminals.get_mut(&tab_id) else { return };
        term.more = None;
        let Some(block) = term.shell.blocks.iter().chain(term.shell.live.iter()).find(|b| b.id == block_id) else { return };
        let output = |rows: &[crate::ghostty::Row]| rows.iter().map(|r| row_text(r).trim_end().to_owned()).collect::<Vec<_>>().join("\n");
        match action {
            BlockAction::CopyCommand => tx.copy(block.command.clone()),
            // Copy output takes what the block shows (filtered rows while filtering).
            BlockAction::CopyOutput => {
                let shown: Vec<crate::ghostty::Row> = term.visible_lines(block).into_iter().cloned().collect();
                tx.copy(output(&shown));
            }
            BlockAction::CopyAll => {
                let text = [block.command.clone(), output(&block.lines)].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
                tx.copy(text);
            }
            BlockAction::Reuse => {
                let command = block.command.clone();
                if command.is_empty() { return; }
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.draft.replace_text(&command);
                    tab.draft.focused = true;
                }
            }
            BlockAction::Collapse => {
                if !term.collapsed.remove(&block_id) { term.collapsed.insert(block_id); }
            }
        }
    }
}
