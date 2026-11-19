//! Shared application state. Cloned into every Axum handler.

use std::sync::{Arc, RwLock};

use council_core::{AgentSpec, BoardStore};
use council_knowledge::KnowledgeService;
use council_store::PgStore;
use tokio::sync::broadcast;

use crate::bus::Bus;
use crate::workflow::WorkflowEngine;

/// Capacity of the in-process broadcast channel that fans Redis events
/// out to WebSocket clients. Tune up if you expect bursts.
pub const WS_BROADCAST_CAPACITY: usize = 1024;

#[derive(Clone)]
pub struct AppState {
    pub bus: Bus,
    pub board_store: BoardStore,
    pub agents: Arc<RwLock<Vec<AgentSpec>>>,
    pub pg_store: Option<PgStore>,
    pub knowledge: Arc<KnowledgeService>,
    pub workflow_engine: Option<Arc<WorkflowEngine>>,
    /// Sender for the in-process event broadcast. Every Redis event the
    /// orchestrator receives is also pushed here so WS clients can read it.
    pub events_tx: broadcast::Sender<council_core::EventEnvelope>,
}

impl AppState {
    pub fn new(bus: Bus, board_store: BoardStore) -> Arc<Self> {
        Self::with_agents(bus, board_store, Vec::new())
    }

    pub fn with_agents(
        bus: Bus,
        board_store: BoardStore,
        agents: Vec<AgentSpec>,
    ) -> Arc<Self> {
        let knowledge = Arc::new(KnowledgeService::from_env(None));
        Self::with_services(bus, board_store, agents, None, knowledge)
    }

    pub fn with_services(
        bus: Bus,
        board_store: BoardStore,
        agents: Vec<AgentSpec>,
        pg_store: Option<PgStore>,
        knowledge: Arc<KnowledgeService>,
    ) -> Arc<Self> {
        let workflow_engine = pg_store
            .clone()
            .map(|pg| Arc::new(WorkflowEngine::new(pg, Arc::new(bus.clone()))));
        let (events_tx, _rx) = broadcast::channel(WS_BROADCAST_CAPACITY);
        Arc::new(Self {
            bus,
            board_store,
            agents: Arc::new(RwLock::new(agents)),
            pg_store,
            knowledge,
            workflow_engine,
            events_tx,
        })
    }
}
