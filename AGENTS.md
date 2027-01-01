# AGENTS.md — `koyukibridge`

Rules for any AI agent or contributor working in this repository:

1. **No custom P2P/VPN networking.** All device-to-device communication must go through `koyukid` via `koyuki-ipc` (`IpcClient` / Local IPC).
2. **Ponytail discipline:** Keep changes minimal, clean, and direct. No speculative abstractions or unused flags. Every non-trivial logic block needs a small unit test.
3. **Security at boundaries:** Sanitize incoming filenames (`koyuki.fs`) to basenames only, write atomically via `.part` then rename, and guard clipboard broadcasts with anti-loop echo tracking.
4. **Git commits:** Atomic Conventional Commits. Never add `Co-Authored-By:` or `Generated with ...` trailers.
5. **Channel contracts:** Follow `koyuki` core namespaces: `koyuki.clip`, `koyuki.fs`, `koyuki.remote`.
