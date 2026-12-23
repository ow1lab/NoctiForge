pub mod clean;
pub mod import;
pub mod invoke;
pub mod push;
pub mod remote;

#[cfg(test)]
mod test_repository;

const ARTIFACT_REPOSITORY_PATH: &str = "/var/lib/noctiforge/cli";
