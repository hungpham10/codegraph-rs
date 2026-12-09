//! Cached per-function flow data.

use super::regions::build_flow_data;
use super::types::FlowData;
use crate::GraphIndex;
use codegraph_core::{Error, SymbolId};
use std::collections::HashMap;
use std::sync::Arc;

/// Lazily built `FlowData`, shared by every state of one exploration.
#[derive(Default)]
pub struct FlowCache {
    cache: HashMap<SymbolId, Arc<FlowData>>,
}

impl FlowCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Flow data for `func`, or `None` when the symbol has no chain (library
    /// call, unresolved callee) — callers treat that as a leaf.
    pub async fn get(
        &mut self,
        func: SymbolId,
        graph: &GraphIndex,
    ) -> Result<Option<Arc<FlowData>>, Error> {
        if let Some(data) = self.cache.get(&func) {
            return Ok(Some(data.clone()));
        }
        let flow = match graph.flow(func).await {
            Ok(flow) => flow,
            Err(Error::Invalid(_)) => return Ok(None),
            Err(other) => return Err(other),
        };
        let data = Arc::new(build_flow_data(&flow));
        self.cache.insert(func, data.clone());
        Ok(Some(data))
    }

    /// Entry function data; the entry itself must exist.
    pub async fn entry(
        &mut self,
        func: SymbolId,
        graph: &GraphIndex,
    ) -> Result<Arc<FlowData>, Error> {
        match self.get(func, graph).await? {
            Some(data) => Ok(data),
            None => Err(Error::Invalid(format!("chain for {func} not found"))),
        }
    }
}
