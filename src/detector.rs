use serde_json::Value;
use std::collections::VecDeque;

/// Window includes the current occurrence. Unit: completed tool calls per
/// (session, node), in settlement order. Non-tool turns do not evict entries.
pub const WINDOW: usize = 32;

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    pub name: String,
    pub args: Value,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
pub(crate) struct Detector(VecDeque<(u64, Tool)>);

impl Detector {
    pub(crate) fn history(&self) -> impl DoubleEndedIterator<Item = &(u64, Tool)> {
        self.0.iter()
    }
    pub fn record(&mut self, turn: u64, tool: Tool, threshold: usize) -> Option<Vec<u64>> {
        if self.0.len() == WINDOW {
            self.0.pop_front();
        }
        self.0.push_back((turn, tool));
        let current = &self.0.back()?.1;
        let matches: Vec<_> = self
            .0
            .iter()
            .filter(|(_, t)| t == current)
            .map(|(id, _)| *id)
            .collect();
        (matches.len() >= threshold).then_some(matches)
    }
}
