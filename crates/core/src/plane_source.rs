//! The plane source repository's reader: [`MergeReads`](mintswarm_domain::hosting::MergeReads)
//! of the repository mintswarm-server itself is built from, built from the plane's settings
//! alone, so bare `migrate` can build it as `serve` does.

use mintswarm_config::PlaneConfig;
use mintswarm_github::{ClientError, GitHubMergeReads, Token};

/// The reader of `config`'s plane source repository, `source_repository.repo`, at
/// `github.api`, sent with `source_repository.token` when one is given and with no
/// `Authorization` header otherwise.
///
/// It reads no `apps`, no `secret_store` and no installation: the token, when given, is the
/// plane's own, taken as it stands and never expiring. A repository GitHub would not accept
/// as `owner/name` is [`ClientError::InvalidName`].
pub fn plane_source_reads(config: &PlaneConfig) -> Result<GitHubMergeReads, ClientError> {
    let source = &config.source_repository;
    let token = source
        .token
        .as_ref()
        .map(|token| Token::new(token.expose().to_owned(), u64::MAX));
    GitHubMergeReads::new(&config.github.api, &source.repo, token)
}
