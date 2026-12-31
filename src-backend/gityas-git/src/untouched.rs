//! Files that a comparison with the index reports as modified although there is nothing to stage or discard.
//!
//! Line-ending settings (`core.autocrlf`, `text` / `eol` in `.gitattributes`) make the file on disk differ from the
//! stored one, and two cases then look like a change:
//! * the size on disk is not the one recorded in the index, but staging would store the very same content;
//! * the stored file itself breaks the rule (committed with CRLF, but `.gitattributes` says `text`): staging would
//!   store something else, yet the file on disk is exactly what a checkout writes, so discarding it changes nothing.
//!   git hides this one only as long as the size and time in the index match.

use std::io::Read;
use std::path::Path;

use gix::bstr::{BStr, ByteSlice};
use gix::filter::plumbing::pipeline::convert::ToGitOutcome;

use crate::filters::Lookup;
use crate::gitoxide::gix_error;
use crate::status::path_from_bytes;

/// Larger files are taken as modified without converting them: every status would have to read them whole.
const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Checks files one at a time; the filters are set up on first use, most statuses need none.
pub(crate) struct Untouched<'repo> {
    repo: &'repo gix::Repository,
    tools: Option<Tools<'repo>>,
}

struct Tools<'repo> {
    pipeline: gix::filter::Pipeline<'repo>,
    index: gix::worktree::IndexPersistedOrInMemory,
    external: Lookup<'repo>,
}

impl<'repo> Untouched<'repo> {
    pub(crate) fn new(repo: &'repo gix::Repository) -> Self {
        Self { repo, tools: None }
    }

    /// The file at `path` (repository-relative) holds the stored content `id`, as staging or a checkout converts it.
    /// `false` whenever that is not certain: links, files with an external filter (Git LFS), large or unreadable ones.
    pub(crate) fn check(&mut self, path: &BStr, id: &gix::oid) -> bool {
        self.try_check(path, id).unwrap_or_else(|err| {
            tracing::debug!(%path, "could not compare a file with its stored form: {err}");
            false
        })
    }

    fn try_check(&mut self, path: &BStr, id: &gix::oid) -> gityas_core::Result<bool> {
        let rel = path_from_bytes(path);
        let Some(full) = self.repo.workdir().map(|dir| dir.join(&rel)) else {
            return Ok(false);
        };
        let meta = std::fs::symlink_metadata(&full)?;
        let stored_len = self.repo.find_header(id).map_err(gix_error)?.size();
        if !meta.is_file() || meta.len().max(stored_len) > MAX_BYTES {
            return Ok(false);
        }
        if meta.len() == stored_len && std::fs::read(&full)? == self.repo.find_object(id).map_err(gix_error)?.data {
            return Ok(true);
        }
        let tools = self.tools()?;
        if tools.external.is_filtered(&rel)? {
            return Ok(false);
        }
        tools.converts_to(&full, &rel, path, id)
    }

    fn tools(&mut self) -> gityas_core::Result<&mut Tools<'repo>> {
        if self.tools.is_none() {
            let (pipeline, index) = self.repo.filter_pipeline(None).map_err(gix_error)?;
            let external = Lookup::new(self.repo, &index, crate::filters::drivers(self.repo)?)?;
            self.tools = Some(Tools { pipeline, index, external });
        }
        self.tools
            .as_mut()
            .ok_or_else(|| gityas_core::GitYasError::Git("no filter pipeline".into()))
    }
}

impl Tools<'_> {
    fn converts_to(&mut self, full: &Path, rel: &Path, path: &BStr, id: &gix::oid) -> gityas_core::Result<bool> {
        let repo = self.pipeline.repo();
        let file = std::fs::File::open(full)?;
        match self.pipeline.convert_to_git(file, rel, &self.index) {
            // Nothing converts this file, so its bytes are its content, and those differ.
            Ok(ToGitOutcome::Unchanged(_)) => return Ok(false),
            Ok(ToGitOutcome::Buffer(clean)) if clean == repo.find_object(id).map_err(gix_error)?.data => return Ok(true),
            // An error: `core.safecrlf` refuses to store the file. A checkout may still have written it.
            Ok(_) | Err(_) => {}
        }
        let stored = repo.find_object(id).map_err(gix_error)?;
        let mut written = Vec::new();
        self.pipeline
            .convert_to_worktree(&stored.data, path.as_bstr(), Default::default())
            .map_err(gix_error)?
            .read_to_end(&mut written)?;
        Ok(written == std::fs::read(full)?)
    }
}
