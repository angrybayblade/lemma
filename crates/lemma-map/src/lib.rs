//! A workspace as nested clusters a person can open: repositories hold
//! services, services hold their operations and code, code is directories,
//! files and functions. A view is what shows for the clusters that are
//! open, with every relationship drawn between the nearest things shown.
//!
//! The model is pure: it takes facts already read from a workspace and
//! knows nothing of how they were read or how a view is drawn.

mod chain;
mod facts;
mod search;
mod tree;
mod uses;
mod view;

pub use chain::{CHAIN_STEPS, Chain, ChainNode, LeftOut, NODES_PER_STEP, chain};
pub use facts::{Call, Facts, Operation, Route};
pub use search::{DEFAULT_MATCHES, SearchHit, SearchIndex};
pub use tree::{Counts, Node, NodeKind, RelationshipKind, Tree};
pub use uses::{Use, UseGraph, UseNode, chain_of_uses};
pub use view::{CHILDREN_SHOWN, REST_SUFFIX, View, ViewNode, ViewRelationship, view};
