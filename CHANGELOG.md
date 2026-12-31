# Changelog

Release notes for GitYas, shown in the app's **What's new** dialog after an update and when you click the version
in the bottom-left corner. The file is compiled into the app, so each build shows the notes it shipped with.

How to write it:

- One `## [X.Y.Z] - YYYY-MM-DD` section per release, newest first. The version must match
  `[workspace.package] version` in `Cargo.toml`; the release workflow refuses to build a tag without its section.
- `## [Unreleased]` collects notes for the next version and is never shown in the app. Rename it when you release.
- Group with `### Added`, `### Changed`, `### Fixed`, `### Removed`. Markdown: lists, **bold**, _italic_, `code`,
  [links](https://example.com) and code blocks.
- Write for users, not for the commit log: what they can now do, what behaves differently, what is fixed.

## [1.3.2] - 2026-12-31

### Fixed

- **Files without real changes no longer get stuck in the list.** Files that differ only by line endings that Git
  converts (`core.autocrlf` or `.gitattributes`) could show the same lines removed and added, or "No file changes", and
  come back after every discard. They are no longer listed.
- **No more "It isn't merged" warning for branches merged on GitHub or GitLab.** Deleting a local branch now also
  recognizes merges on the remote's main branch that you have fetched but not pulled, including squash and rebase merges.
- **Git LFS files no longer block switching branches.** Right after a switch, discard or stash, an unchanged file could
  count as edited, so the next switch or stash pop was refused with a conflict. This mostly happened on Linux.

## [1.3.1] - 2026-12-27

### Added

- **Loading overlay for big operations.** When switching or merging branches, staging, stashing or similar takes more
  than a moment, GitYas shows what it is doing and blocks other actions until it is done. Fetch, Pull and Push get a
  few seconds before it appears, and can be cancelled from it.
- **Git LFS works.** Large files tracked with Git LFS are committed as pointers and uploaded when you push, and
  switching branches brings back the real files. Other filters set up in `.gitattributes` work too.
- **Commit and push hooks run.** `pre-commit`, `prepare-commit-msg`, `commit-msg`, `post-commit` and `pre-push` run as
  they do with Git, except for merge commits. If a hook refuses a commit or push, GitYas shows its message. This needs
  Git to be installed.

### Changed

- **Notifications go away on their own after 4 seconds**, warnings and errors included. Rest the pointer on one to keep
  it; the bell in the bottom-left corner still lists them all.

### Fixed

- **The background fetch no longer blocks the app.** Staging, diffs and commits used to wait until it was done, up to
  30 seconds on a bad connection. Cancelling a fetch from a server that does not answer is quick now, too.
- **One locked file no longer hides your changes.** When another program had a changed file open, the list of changes
  could stop updating or never load. The file is now listed with the others.
- **Force push never deletes commits you haven't seen.** If someone pushed since your last fetch, GitYas stops and asks
  you to fetch first.
- **Links in Markdown previews and What's new open in your browser.**
- **Discarded files no longer stay in the list.** With Windows line endings (`core.autocrlf`), files you discarded could
  still show as changed. Files already stuck like that go away when you discard them again.
- **No more surprise sign-in windows.** The background fetch only uses a login that is already saved. Git's sign-in
  window opens only for something you start yourself, such as Fetch, Pull or Push.
- **The GitHub token link opens the right page.** It now goes to classic personal access tokens instead of
  fine-grained ones, which GitYas does not support.

## [1.3.0] - 2026-12-10

### Added

- **Image diffs.** Changed images now show as pictures instead of "Binary file not shown". Compare the two versions
  **2-up** (side by side), with a **Swipe** divider you drag across, as an **Onion skin** that fades one over the
  other, or as a **Difference** view that lights up every pixel that changed and outlines the changed area. Scroll to
  zoom at the pointer, drag to pan, and double-click to switch between fit and 100 %. Pixel art stays sharp when
  zoomed. Works for PNG, JPEG, GIF, BMP, WebP, TIFF, TGA, ICO, QOI, PNM, DDS (BC1-BC7), OpenEXR and HDR (tone mapped),
  Photoshop PSD, SVG, Krita and OpenRaster, and the saved thumbnails of Blender `.blend` and Unreal `.uasset` /
  `.umap` files.
- **Rendered Markdown.** `.md` files open as the rendered document, before, after or side by side.
- **Preview / Code toggle** for files that are both: SVG and Markdown. Switch to **Code** for the usual text
  diff; GitYas remembers your choice for the next file.

## [1.2.1] - 2026-12-04

### Added

- **Folder browser for large untracked folders.** Click a grouped folder in **Unstaged files** to browse what is
  inside it, in place of the diff. You can filter by name, expand subfolders, and select files and folders with
  Ctrl/Cmd+click, Shift+click and Ctrl/Cmd+A. Then stage or discard just the selected ones.
- **Middle-click autoscroll**, like in a web browser. Click the middle mouse button in the diff viewer, blame view or
  merge editor, then move the mouse away from the marker to scroll that way (up, down, sideways or diagonally),
  faster the further you go. Click again or press Esc to stop. Holding the middle button works too: scrolling stops
  when you let go.

### Changed

- An untracked folder with more than 500 files (for example a leftover `target/` or `node_modules/` that is no
  longer ignored) now shows up as one folder entry instead of thousands of files. This keeps GitYas fast. Staging,
  discarding or stashing the folder includes every untracked file in it; discarding keeps ignored files and removes
  the folders it empties. Folders that are part of the last commit are always listed file by file.

### Fixed

- Repositories with a huge untracked folder no longer slow GitYas down while it lists changes or watches for edits.

## [1.2.0] - 2026-11-28

### Added

- **File history and blame.** The file viewer's new **History** and **Blame** buttons open the file's history full
  screen, like the merge editor: every commit that changed the file (renames followed) is pinned on the left, and
  the right shows the selected commit's changes or who last changed each line as of that version. Use ↑ / ↓ to move
  through the versions; ✕ or Esc goes back to the diff.
- **Settings → Appearance → Swap the Changes and Branches panels** puts the Changes panel on the right and the
  Branches panel on the left.
- Speed mode's **Switch branch** also lists remote branches; checking one out creates or updates its local branch.

### Changed

- Speed mode: **S** opens your stashes (stash all changes at the top, then apply, pop or delete a stash) and **T**
  opens your tags (type a name at the top to create one, Ctrl+Enter to also push it, then push, check out, copy or
  delete a tag). The separate "Pop latest stash" key is gone.

## [1.1.1] - 2026-11-26

### Changed

- The merge editor opens with the first conflict centred in every pane, and moving between conflicts centres each
  one too.
- Commit and stash details close when you click anywhere outside them, except on another commit (which shows its
  details instead).
- The file viewer closes once its file has no changes left, for example after you commit it.
- The add-repository dialog remembers the last folder you picked and starts there, including as the default clone
  location.

### Fixed

- Long lines in the merge editor can now be scrolled sideways; the line numbers stay in place.
- Long worktree branch names in the branches sidebar end in an ellipsis instead of running over the worktree's
  name.
- **What's new** shows the right release notes after an update.
- Comments are easier to read in dark mode, including on highlighted word changes in diffs.

## [1.1.0] - 2026-11-25

### Added

- **Worktrees** in the branches sidebar: see every worktree of the repository and the branch each one is on, add
  one on a new or existing branch (also from a branch's **Check out in new worktree…**), open it in a tab, and
  remove or prune it. Worktrees added or removed from the command line appear on their own.

### Changed

- Introduced Gitoxide for native Rust git bindings and vastly improved performance of loading and switching repositories.

## [1.0.0] - 2026-11-23

The first open-source release of GitYas: a free, offline-first Git client written in Rust. No account, no sign-in
and nothing sent anywhere except to your own git remotes and the update check.

### Added

- **History**: the commit graph with branches, tags and stashes, commit details, and checkout, branch, tag
  and reset from the graph.
- **Changes**: stage and unstage files or single hunks, commit, stash and pop, discard changes. Drag files out of
  the Changes panel into other apps or folders.
- **Diffs**: hunk, inline and side-by-side views with syntax highlighting and word-level changes. Select diff text
  and copy it with or without the added or removed lines.
- **Merge conflicts**: a built-in merge editor with several layouts.
- **Remotes**: clone, fetch, pull and push over HTTPS (personal access tokens for GitHub, GitLab, Bitbucket and Azure
  DevOps, kept in the system keychain, or your existing git credentials) and SSH (ssh-agent and your default keys).
  Background fetch keeps branches current.
- **Speed mode**: a compact, always-on-top keyboard panel for staging, committing, pushing, branches, stashes and
  tags, with a global shortcut and configurable keys.
- **Profiles**: separate sets of repositories, settings, commit signature and credentials.
- Your commit signature is filled in from your git config (`user.name` / `user.email`) when none is set.
- Light, dark and system themes; zoom.
- Automatic updates from GitHub Releases, verified with a signature before they install.
