//! HTTP contract facts: operations from `OpenAPI` documents and route code,
//! and the calls consumers make, from TypeScript and Python source.
//!
//! Extractors report what the sources say; mapping those reports to a
//! grammar's relations, by each repository's role, is the caller's job.

mod aliases;
mod code;
mod openapi;
mod paths;
mod source;
mod tsconfig;

pub use aliases::implied_aliases;
pub use code::{
    ClientCall, CodeError, CodeFacts, CodeOptions, HeldClass, ImportBinding, Location, MemberCall,
    Mention, MethodPath, Mount, PathReference, Reexport, RequestArguments, ResultRead, SchemaUnion,
    SchemaUse, UnreadRequest, extract, facts_language, facts_of,
};
pub use openapi::{
    Field, Operation, Parameter, is_yaml_document, operations, operations_where, served_under,
};
pub use paths::{
    Base, bases_of_documents, canonical_method, canonical_path, canonical_route, document_bases,
    has_marker, is_test_file, names_base, path_markers, path_under_base,
};
pub use source::{
    ListedFile, Listings, SourceError, SourceFile, contents_key, file_exists, is_under_any,
    list_files, list_with_blobs, read_file, read_files, read_files_where, read_from_disk,
    read_listed, read_paths, written_words,
};
pub use tsconfig::PathAliases;
