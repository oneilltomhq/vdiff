Instructions for AI coding agents working in this repository.

# vdiff

A contact sheet of the frames where a film changed. `README.md` says what it does and where it came from; the head of `src/lib.rs` says how it differs from agent-browser's original and gives the measurement behind each constant. A constant is changed with a measurement, and the comment says on what.

Output file names (`<film>.contact-sheet.png`, `.band<n>.png`, `.<n>.png`) are an interface: upfront's skills and scripts read them.

## Layout

Bare-repo worktree layout. `.bare/` is the repository; `main/` is always checked out on `main`; every other branch is a sibling directory named exactly after it: `vdiff/<branch>/`.

Never edit a file in `main/`, and never `git switch`, `git checkout` or commit there. The one exception is landing a branch.

Start a branch from `vdiff/`, not from inside a worktree: `git worktree add <branch> -b <branch> main`.

A finished branch lands as one merge commit (`git merge --no-ff <branch>` from `main/`, or `gh pr merge --merge` once there is a remote), never a squash or a rebase; then `git worktree remove <branch>` from `vdiff/`. Landing needs an explicit yes.

Never merge one branch into another, and never merge `main` into a branch. When a branch has fallen behind, rebase it from its worktree: `git rebase main`.

Build in the worktree's own `target/`. Never set `CARGO_TARGET_DIR`.

To recreate the layout: `git clone --bare <url> .bare && echo 'gitdir: ./.bare' > .git && git worktree add main main && ln -s main/CLAUDE.md CLAUDE.md`.
