# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Providers & Keys** lets you choose the models for answers, file list review and passage reading independently. Each choice saves immediately. Switching providers resets all three to Automatic.
- **Check again** refreshes Codex models and reasoning levels from your sign-in. The bundled list now includes GPT-6.3 Astra and GPT-6.1 Terra. Codex defaults to Astra 6.3 Medium for answers and Luna Low for both survey steps.

- **The Prompt Enhancer** writes a detailed version of your request in your own voice. The files and lines it found stay in a separate panel. Answer its questions, ask for changes or edit the prompt to keep going.
- AI apps that write their own result can request checked facts and gaps directly with `context_answer` and `factsOnly: true`.
- **Deeper answers work the same way**, in the app and for AI apps (`context_answer` with `thorough`). They return the places that matter, what was looked for and not found, and how many files were looked at.
- Search and answers say what they can't see: a paused folder, files still waiting, files that can't be read, and file types that are left out.
- Installer scripts, system descriptions and about 30 more text formats are searchable (`.nsi`, `.nsh`, `.iss`, `.wxs`, `.manifest`, `.plist`, `.service` and others). Existing folders pick them up by themselves after the update.
- First public source release: README, contributing guide, security policy, code of conduct, issue and pull request templates.
- Godot projects are searchable: GDScript (`.gd`), Godot shaders, scenes (`.tscn`) and `project.godot` count as code, and Godot's cache (`.godot/`) and `.import` / `.uid` files are skipped. About 90 more code file types are recognised too (Julia, GLSL, HLSL, WGSL, Solidity, Nix, Groovy and others). Existing folders pick them up by themselves after the update.

### Changed

- Thorough answers and prompts start reading selected passages while the file list is still being graded. The grader sees every section outline while the planner works out alternative searches. Readers can trace a name through one file with local search. Readers can verify requests from follow-ups and second looks while other reads finish. Local searches cover the request and each need. When the grader names a file without lines, local vectors locate a passage even outside the global top results. Claude defaults to Haiku 5.5 for grading and Sonnet 5.6 at low effort for reading. Sonnet costs more per read.
- Progress counts files with passages already read. The survey waits for selected reads to finish and reports unread material if a reader fails. It retries an invalid or oversized plan and reports when it falls back to the full request. The survey stops on a provider limit with no short retry interval, even when the provider gives the reset time only in words.
- **The background service uses far less memory.** On Windows it rests at about 110 MB instead of up to 5 GB with the large search model, and starts at 30 MB instead of 700 MB. The search model is loaded when something is searched or indexed and let go when it is idle, and the file reader starts only when there are files to read.
- Claude sign-in runs use about half of your plan per request: Claude Code no longer sends each prompt a second time to name the session, and no longer pays for a cache that is never read.
- A used-up AI plan is said at once, with the time left, instead of waiting for up to ten minutes.
- A folder set to "Code" now skips JSON that isn't project configuration (asset lists, reports, test data) and Godot `.tres` resources, so code comes first in its results. `package.json`, `tsconfig.json`, other settings files and files in a `config` folder are still searched; "Documents and code" still searches every JSON file.

### Fixed

- Fixed sign-in provider checks with Codex CLI 0.178. Codex now receives the same short writing instructions as Claude.
- The survey now keeps distinct findings supported by the same quotation. Second readers check conditions and exceptions across the full cited range. Readers can supply follow-up targets as plain text, and malformed entries are now reported.
- A bad file list reply could make thousands of passages look like failed reads. The survey now keeps valid picks, retries uncertain entries once and distinguishes incomplete list reviews from unread selections. A follow-up can no longer suppress an independent request for the same evidence.
- Only one background service runs per user, also when several AI apps start at the same moment, when the service is just stopping, or when it is slow to start.
- macOS: an AI app that connected in the instant the service started could be told that the connection is not safe.
- macOS: folders no longer turn "not available" after a restart of the Mac. A disk is recognised by its own id instead of the number macOS gives it when it is mounted.
- A damaged search index repairs itself: it is replaced and the files are read again, while exact-word search keeps working.
- A crash at one exact moment while a new search index was being created left that index unusable.
- AI apps that follow the current MCP version can subscribe to status changes; the folder list resource now sends its updates too.

### Removed

- The "Only list the files" folder mode ("Files only"). A folder set to it is paused after the update, so nothing in it is read, and the app asks once whether to search its contents or remove it.

## [0.1.0] - not yet released

The first beta. Windows 10 and 11, x64.

### Added

- Desktop app with a first-run wizard: choose a folder, optionally add an AI provider, connect Claude Desktop.
- Local hybrid search (meaning plus exact words) over text, Markdown, code, HTML, PDF, Word, Excel and PowerPoint files, with a bundled model and no account or API key.
- Live folder sync: new, changed and deleted files are picked up automatically, with pause and resume.
- Graphics-card acceleration through DirectML when available, with a silent fallback to the CPU.
- Optional larger and multilingual search models, downloaded only after you choose them.
- MCP server for AI apps: `context_search` and `list_folders`, plus `context_answer` with an AI provider, and `add_folder` and `sync_folder` when you turn them on.
- One-click connect for Claude Desktop (classic and Microsoft Store), Cursor and VS Code, and setup text for other MCP apps.
- AI providers with a key (stored in Windows Credential Manager), local Ollama and vLLM, and "Claude (sign in)" and "Codex (sign in)" through the vendors' own command-line tools.
- Written answers with numbered citations, and a Prompt Enhancer page in the app, both asking before anything is sent to a provider.
- App pages for search, folders and folder groups, providers, connected apps, activity and settings.
- Per-app folder access, and an optional HTTP connection on `127.0.0.1` with a password per tool.
- Administrator policies (`policy.toml` or the registry) that can switch features off.
- Per-user NSIS installer and MSI, plus offline variants that include WebView2. Not code-signed yet.
