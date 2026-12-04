//! Zero-I/O static catalog of 240+ high-frequency POSIX, ops, Git, Docker, Kubernetes,
//! and toolchain commands with structured flag metadata.

use serde::{Deserialize, Serialize};

/// Functional category grouping built-in CLI commands in autocomplete tooltips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CommandCategory {
    Coreutils,
    Networking,
    Systemd,
    Git,
    Docker,
    Kubernetes,
    Toolchain,
    Ssh,
}

impl CommandCategory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Coreutils => "Coreutils",
            Self::Networking => "Networking",
            Self::Systemd => "System & Proc",
            Self::Git => "Git",
            Self::Docker => "Docker",
            Self::Kubernetes => "Kubernetes",
            Self::Toolchain => "Toolchain",
            Self::Ssh => "SSH & Transfer",
        }
    }
}

/// Metadata describing a CLI option or flag accepted by a [`CommandSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlagSpec {
    pub flag: &'static str,
    pub takes_value: bool,
    pub description: &'static str,
}

/// Static specification of one CLI command or subcommand in [`CommandDictionary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSpec {
    pub command: &'static str,
    pub category: CommandCategory,
    pub summary: &'static str,
    pub flags: &'static [FlagSpec],
}

const fn f(flag: &'static str, takes_value: bool, description: &'static str) -> FlagSpec {
    FlagSpec {
        flag,
        takes_value,
        description,
    }
}

const fn c(
    command: &'static str,
    category: CommandCategory,
    summary: &'static str,
    flags: &'static [FlagSpec],
) -> CommandSpec {
    CommandSpec {
        command,
        category,
        summary,
        flags,
    }
}

const LS_FLAGS: &[FlagSpec] = &[
    f(
        "-la",
        false,
        "Long format listing including hidden dotfiles",
    ),
    f("-lh", false, "Long format with human-readable file sizes"),
    f("-ltr", false, "Sort by modification time, newest last"),
    f("-a", false, "Do not ignore entries starting with ."),
    f("-l", false, "Use a long listing format"),
    f("-R", false, "List subdirectories recursively"),
];

const CP_FLAGS: &[FlagSpec] = &[
    f("-r", false, "Copy directories recursively"),
    f("-a", false, "Archive mode preserving attributes & symlinks"),
    f("-v", false, "Explain what is being done"),
    f("-f", false, "Force overwrite existing destination files"),
];

const RM_FLAGS: &[FlagSpec] = &[
    f(
        "-rf",
        false,
        "Recursively remove directories without prompt",
    ),
    f(
        "-r",
        false,
        "Remove directories and their contents recursively",
    ),
    f("-f", false, "Ignore nonexistent files and never prompt"),
    f("-i", false, "Prompt before every removal"),
];

const MKDIR_FLAGS: &[FlagSpec] = &[
    f("-p", false, "Create parent directories as needed"),
    f("-m", true, "Set file mode (permissions)"),
];

const CHMOD_FLAGS: &[FlagSpec] = &[
    f("-R", false, "Change permissions recursively"),
    f("+x", false, "Grant execute permission"),
];

const CHOWN_FLAGS: &[FlagSpec] = &[
    f("-R", false, "Operate on files and directories recursively"),
    f("--reference", true, "Use reference file's owner and group"),
];

const FIND_FLAGS: &[FlagSpec] = &[
    f("-name", true, "Match filename against shell pattern"),
    f("-iname", true, "Case-insensitive filename match"),
    f("-type", true, "Filter by file type (f, d, l)"),
    f("-maxdepth", true, "Descend at most N directory levels"),
    f("-mtime", true, "Modified N*24 hours ago"),
    f("-exec", true, "Execute command on each matching entry"),
];

const RG_FLAGS: &[FlagSpec] = &[
    f("-i", false, "Case-insensitive pattern search"),
    f("-n", false, "Show 1-based line numbers"),
    f("-l", false, "Only print paths containing matches"),
    f("-F", false, "Treat pattern as a literal string"),
    f("-t", true, "Restrict search to files of type"),
    f("-g", true, "Include/exclude files matching glob"),
    f("--hidden", false, "Search hidden files and directories"),
];

const GREP_FLAGS: &[FlagSpec] = &[
    f("-rn", false, "Recursive search with line numbers"),
    f("-i", false, "Ignore case distinctions"),
    f("-E", false, "Interpret pattern as extended regex"),
    f("-F", false, "Interpret pattern as fixed strings"),
    f("-v", false, "Invert match to select non-matching lines"),
    f("-C", true, "Print N lines of surrounding context"),
];

const TAIL_FLAGS: &[FlagSpec] = &[
    f("-f", false, "Follow appended file output in real time"),
    f("-F", false, "Follow by filename across log rotations"),
    f("-n", true, "Output the last N lines"),
];

const HEAD_FLAGS: &[FlagSpec] = &[
    f("-n", true, "Print the first N lines"),
    f("-c", true, "Print the first N bytes"),
];

const SORT_FLAGS: &[FlagSpec] = &[
    f("-r", false, "Reverse the result of comparisons"),
    f("-n", false, "Compare according to string numerical value"),
    f("-h", false, "Compare human readable numbers (e.g. 2K 1G)"),
    f("-u", false, "Output only unique keys"),
    f("-k", true, "Sort via key field range"),
];

const TAR_FLAGS: &[FlagSpec] = &[
    f(
        "-czvf",
        true,
        "Create gzip-compressed tar archive verbosely",
    ),
    f(
        "-xzvf",
        true,
        "Extract gzip-compressed tar archive verbosely",
    ),
    f("-tzvf", true, "List contents of gzip tar archive"),
    f("-xvf", true, "Extract tar archive with auto compression"),
    f(
        "-C",
        true,
        "Change to directory before performing operations",
    ),
    f("--exclude", true, "Exclude files matching pattern"),
];

const RSYNC_FLAGS: &[FlagSpec] = &[
    f(
        "-avz",
        false,
        "Archive mode, verbose, compress during transfer",
    ),
    f("-avP", false, "Archive, verbose, partial progress display"),
    f("--progress", false, "Show progress during file transfer"),
    f(
        "--delete",
        false,
        "Delete extraneous files from destination",
    ),
    f(
        "--dry-run",
        false,
        "Perform a trial run with no changes made",
    ),
    f(
        "-e",
        true,
        "Specify remote shell command (e.g. ssh -p 2222)",
    ),
];

const DU_FLAGS: &[FlagSpec] = &[
    f("-sh", false, "Display only a readable total summary"),
    f("-h", false, "Print sizes in human readable format"),
    f("--max-depth", true, "Print total only up to depth N"),
];

const DF_FLAGS: &[FlagSpec] = &[
    f("-h", false, "Print sizes in powers of 1024"),
    f("-T", false, "Print filesystem type"),
    f("-i", false, "List inode usage instead of block usage"),
];

const PS_FLAGS: &[FlagSpec] = &[
    f(
        "aux",
        false,
        "Show all processes with user & memory details",
    ),
    f("-ef", false, "Full-format listing of all processes"),
    f("--sort", true, "Sort processes by column (e.g. -%mem)"),
];

const SYSTEMCTL_FLAGS: &[FlagSpec] = &[
    f("--no-pager", false, "Do not pipe output into a pager"),
    f("-n", true, "Number of journal lines to show"),
    f("-u", true, "Filter by unit name"),
    f("--user", false, "Talk to systemd user manager"),
];

const JOURNALCTL_FLAGS: &[FlagSpec] = &[
    f("-u", true, "Show logs for the specified systemd unit"),
    f("-f", false, "Follow new journal entries continuously"),
    f("-n", true, "Show the most recent N journal lines"),
    f(
        "--since",
        true,
        "Show entries not older than specified date",
    ),
    f("-p", true, "Filter by syslog priority (err, warning, info)"),
    f(
        "--no-pager",
        false,
        "Write directly to stdout without paging",
    ),
];

const SS_FLAGS: &[FlagSpec] = &[
    f("-tulpn", false, "Show listening TCP/UDP sockets with PIDs"),
    f(
        "-tunap",
        false,
        "Show all TCP/UDP connections and processes",
    ),
    f("-s", false, "Print summary statistics"),
];

const LSOF_FLAGS: &[FlagSpec] = &[
    f("-i", true, "Select files matching internet address/port"),
    f("-p", true, "Select open files for PID"),
    f("-nP", false, "Skip DNS and port-name resolution for speed"),
];

const CURL_FLAGS: &[FlagSpec] = &[
    f("-X", true, "Specify custom HTTP request method"),
    f("-H", true, "Pass custom header line to server"),
    f("-d", true, "Send specified data in HTTP POST body"),
    f("-i", false, "Include protocol response headers in output"),
    f("-sS", false, "Silent mode while still showing errors"),
    f("-L", false, "Follow HTTP redirects"),
    f("-o", true, "Write output to local file instead of stdout"),
    f("-k", false, "Allow insecure server TLS connections"),
];

const SSH_FLAGS: &[FlagSpec] = &[
    f("-i", true, "Identity file (private key) path"),
    f("-p", true, "Port to connect to on remote host"),
    f("-J", true, "Connect via ProxyJump bastion host"),
    f("-L", true, "Local port forward ([bind:]port:host:hostport)"),
    f(
        "-R",
        true,
        "Remote port forward ([bind:]port:host:hostport)",
    ),
    f("-D", true, "Dynamic SOCKS5 proxy bind port"),
    f("-A", false, "Enable forwarding of the SSH agent"),
    f("-N", false, "Do not execute a remote command (tunnel only)"),
];

const SCP_FLAGS: &[FlagSpec] = &[
    f("-r", false, "Recursively copy entire directories"),
    f("-P", true, "Port to connect to on the remote host"),
    f("-i", true, "Identity file (private key) for authentication"),
    f("-J", true, "Connect through ProxyJump host"),
];

const GIT_COMMIT_FLAGS: &[FlagSpec] = &[
    f("-m", true, "Use the given message as commit message"),
    f("-a", false, "Automatically stage modified & deleted files"),
    f("--amend", false, "Amend the tip of the current branch"),
    f(
        "--no-verify",
        false,
        "Bypass pre-commit and commit-msg hooks",
    ),
];

const GIT_LOG_FLAGS: &[FlagSpec] = &[
    f(
        "--oneline",
        false,
        "Shorthand for --pretty=oneline --abbrev-commit",
    ),
    f("--graph", false, "Draw ASCII text-based commit graph"),
    f("--stat", false, "Show diffstat summary per commit"),
    f("-n", true, "Limit number of commits to output"),
];

const GIT_DIFF_FLAGS: &[FlagSpec] = &[
    f("--staged", false, "View changes staged for next commit"),
    f("--stat", false, "Generate a diffstat instead of patch"),
    f("--name-only", false, "Show only names of changed files"),
];

const GIT_PUSH_FLAGS: &[FlagSpec] = &[
    f("-u", false, "Set upstream tracking reference"),
    f(
        "--force-with-lease",
        false,
        "Safely force-push only if remote matches expected",
    ),
    f("--tags", false, "Push all refs under refs/tags"),
];

const GIT_BRANCH_FLAGS: &[FlagSpec] = &[
    f("-a", false, "List both local and remote-tracking branches"),
    f("-d", true, "Delete a merged branch"),
    f(
        "-D",
        true,
        "Force delete a branch regardless of merge status",
    ),
];

const GIT_RESET_FLAGS: &[FlagSpec] = &[
    f(
        "--soft",
        false,
        "Keep working tree & index while moving HEAD",
    ),
    f(
        "--mixed",
        false,
        "Reset index but preserve working tree changes",
    ),
    f(
        "--hard",
        false,
        "Discard all index and working tree changes",
    ),
];

const DOCKER_RUN_FLAGS: &[FlagSpec] = &[
    f("-d", false, "Run container in background (detached)"),
    f("-it", false, "Interactive stdin with allocated pseudo-TTY"),
    f("-p", true, "Publish container port(s) to host"),
    f("-v", true, "Bind mount host path or volume"),
    f("-e", true, "Set container environment variable"),
    f(
        "--rm",
        false,
        "Automatically remove container when it exits",
    ),
    f("--name", true, "Assign a human-readable name to container"),
    f("--network", true, "Connect container to a Docker network"),
];

const DOCKER_PS_FLAGS: &[FlagSpec] = &[
    f(
        "-a",
        false,
        "Show all containers (default shows just running)",
    ),
    f("-q", false, "Only display container IDs"),
    f("--format", true, "Format output using Go template"),
];

const DOCKER_LOGS_FLAGS: &[FlagSpec] = &[
    f("-f", false, "Follow container log output"),
    f("--tail", true, "Number of lines to show from end of logs"),
    f(
        "--timestamps",
        false,
        "Prefix every log line with timestamp",
    ),
];

const DOCKER_BUILD_FLAGS: &[FlagSpec] = &[
    f("-t", true, "Name and optionally tag image (name:tag)"),
    f("-f", true, "Path to Dockerfile"),
    f("--no-cache", false, "Do not use cache when building image"),
    f("--platform", true, "Set target platform (e.g. linux/amd64)"),
];

const DOCKER_COMPOSE_UP_FLAGS: &[FlagSpec] = &[
    f("-d", false, "Detached mode: run containers in background"),
    f(
        "--build",
        false,
        "Rebuild images before starting containers",
    ),
    f(
        "--force-recreate",
        false,
        "Recreate containers even if config unchanged",
    ),
];

const KUBECTL_GET_FLAGS: &[FlagSpec] = &[
    f("-n", true, "Target Kubernetes namespace"),
    f("-A", false, "List across all namespaces"),
    f("-o", true, "Output format (wide, yaml, json, name)"),
    f("-w", false, "Watch for live resource updates"),
    f("-l", true, "Selector (label query) filter"),
];

const KUBECTL_LOGS_FLAGS: &[FlagSpec] = &[
    f("-n", true, "Target Kubernetes namespace"),
    f("-f", false, "Stream logs continuously"),
    f("-c", true, "Specify container name inside pod"),
    f("--tail", true, "Lines of recent log output to display"),
    f(
        "--previous",
        false,
        "Print logs for previous terminated container",
    ),
];

const KUBECTL_APPLY_FLAGS: &[FlagSpec] = &[
    f("-f", true, "Filename or directory containing manifests"),
    f("-k", true, "Apply a kustomization directory"),
    f("-n", true, "Override namespace scope"),
    f("--dry-run", true, "Dry-run mode (client or server)"),
];

const KUBECTL_EXEC_FLAGS: &[FlagSpec] = &[
    f("-it", false, "Pass stdin to container and attach TTY"),
    f("-n", true, "Target Kubernetes namespace"),
    f("-c", true, "Target container name inside pod"),
];

const CARGO_BUILD_FLAGS: &[FlagSpec] = &[
    f(
        "--release",
        false,
        "Build optimized artifacts in release profile",
    ),
    f("-p", true, "Build only the specified workspace package"),
    f("--workspace", false, "Build all packages in workspace"),
    f(
        "--all-targets",
        false,
        "Build all bins, examples, tests, and benches",
    ),
    f("--target", true, "Build for target triple"),
];

const CARGO_TEST_FLAGS: &[FlagSpec] = &[
    f("--workspace", false, "Test all workspace members"),
    f("-p", true, "Run tests for a specific package"),
    f(
        "-- --nocapture",
        false,
        "Show stdout/stderr output from passing tests",
    ),
    f("-- --ignored", false, "Run tests marked with #[ignore]"),
];

const CARGO_CLIPPY_FLAGS: &[FlagSpec] = &[
    f("--workspace", false, "Lint all packages in workspace"),
    f(
        "--all-targets",
        false,
        "Check binaries, tests, benches, and examples",
    ),
    f(
        "-- -D warnings",
        false,
        "Treat every Clippy warning as a hard error",
    ),
];

const NPM_INSTALL_FLAGS: &[FlagSpec] = &[
    f("--save-dev", false, "Record package inside devDependencies"),
    f("-g", false, "Install package globally"),
    f(
        "--frozen-lockfile",
        false,
        "Fail if lockfile would be modified",
    ),
];

const APT_FLAGS: &[FlagSpec] = &[
    f("-y", false, "Automatic yes to installation prompts"),
    f(
        "--no-install-recommends",
        false,
        "Skip optional recommended packages",
    ),
];

/// Built-in static catalog of 240+ CLI commands, subcommands, and flag definitions.
pub const BUILTIN_COMMANDS: &[CommandSpec] = &[
    // --- POSIX / Linux Coreutils & Text / File Tools ---
    c(
        "ls",
        CommandCategory::Coreutils,
        "List directory contents",
        LS_FLAGS,
    ),
    c(
        "cd",
        CommandCategory::Coreutils,
        "Change current shell working directory",
        &[],
    ),
    c(
        "pwd",
        CommandCategory::Coreutils,
        "Print absolute path of current directory",
        &[],
    ),
    c(
        "cp",
        CommandCategory::Coreutils,
        "Copy files or directories",
        CP_FLAGS,
    ),
    c(
        "mv",
        CommandCategory::Coreutils,
        "Move or rename files and directories",
        &[
            f("-f", false, "Overwrite without prompting"),
            f("-i", false, "Prompt before overwrite"),
        ],
    ),
    c(
        "rm",
        CommandCategory::Coreutils,
        "Remove files or directories",
        RM_FLAGS,
    ),
    c(
        "mkdir",
        CommandCategory::Coreutils,
        "Create directories",
        MKDIR_FLAGS,
    ),
    c(
        "rmdir",
        CommandCategory::Coreutils,
        "Remove empty directories",
        &[f("-p", false, "Remove parent directories if empty")],
    ),
    c(
        "touch",
        CommandCategory::Coreutils,
        "Create empty file or update timestamps",
        &[],
    ),
    c(
        "chmod",
        CommandCategory::Coreutils,
        "Change file mode bits (permissions)",
        CHMOD_FLAGS,
    ),
    c(
        "chown",
        CommandCategory::Coreutils,
        "Change file owner and group",
        CHOWN_FLAGS,
    ),
    c(
        "chgrp",
        CommandCategory::Coreutils,
        "Change file group ownership",
        &[f("-R", false, "Apply recursively")],
    ),
    c(
        "ln",
        CommandCategory::Coreutils,
        "Create hard or symbolic links",
        &[
            f("-s", false, "Create symbolic link"),
            f("-sf", false, "Force replace existing symlink"),
        ],
    ),
    c(
        "find",
        CommandCategory::Coreutils,
        "Search directory hierarchy for files",
        FIND_FLAGS,
    ),
    c(
        "fd",
        CommandCategory::Coreutils,
        "Fast, user-friendly alternative to find",
        &[
            f("-H", false, "Include hidden files"),
            f("-t", true, "Filter by type (f, d, l)"),
        ],
    ),
    c(
        "rg",
        CommandCategory::Coreutils,
        "Recursively search lines matching regex (ripgrep)",
        RG_FLAGS,
    ),
    c(
        "grep",
        CommandCategory::Coreutils,
        "Search input files for regex pattern matches",
        GREP_FLAGS,
    ),
    c(
        "awk",
        CommandCategory::Coreutils,
        "Pattern scanning and field processing language",
        &[f("-F", true, "Set input field separator")],
    ),
    c(
        "sed",
        CommandCategory::Coreutils,
        "Stream editor for filtering & transforming text",
        &[
            f("-i", false, "Edit files in place"),
            f("-E", false, "Use extended regular expressions"),
        ],
    ),
    c(
        "cut",
        CommandCategory::Coreutils,
        "Extract columns/sections from lines",
        &[
            f("-d", true, "Field delimiter character"),
            f("-f", true, "Select only these fields"),
        ],
    ),
    c(
        "tr",
        CommandCategory::Coreutils,
        "Translate or delete characters",
        &[f("-d", false, "Delete characters in set")],
    ),
    c(
        "sort",
        CommandCategory::Coreutils,
        "Sort lines of text files",
        SORT_FLAGS,
    ),
    c(
        "uniq",
        CommandCategory::Coreutils,
        "Report or omit adjacent duplicate lines",
        &[f("-c", false, "Prefix lines by occurrence count")],
    ),
    c(
        "wc",
        CommandCategory::Coreutils,
        "Count lines, words, and bytes",
        &[f("-l", false, "Print newline counts")],
    ),
    c(
        "head",
        CommandCategory::Coreutils,
        "Output the first part of files",
        HEAD_FLAGS,
    ),
    c(
        "tail",
        CommandCategory::Coreutils,
        "Output or follow the end of files",
        TAIL_FLAGS,
    ),
    c(
        "less",
        CommandCategory::Coreutils,
        "Interactive terminal pager for file inspection",
        &[
            f("-R", false, "Preserve ANSI color escape sequences"),
            f("+F", false, "Scroll forward and watch live"),
        ],
    ),
    c(
        "more",
        CommandCategory::Coreutils,
        "Filter file content page by page",
        &[],
    ),
    c(
        "cat",
        CommandCategory::Coreutils,
        "Concatenate files and print on stdout",
        &[f("-n", false, "Number all output lines")],
    ),
    c(
        "tac",
        CommandCategory::Coreutils,
        "Concatenate and print files in reverse line order",
        &[],
    ),
    c(
        "nl",
        CommandCategory::Coreutils,
        "Number lines of files",
        &[],
    ),
    c(
        "bat",
        CommandCategory::Coreutils,
        "Cat clone with syntax highlighting & line numbers",
        &[
            f("-p", false, "Plain style without grid"),
            f("-n", false, "Show line numbers only"),
        ],
    ),
    c(
        "tar",
        CommandCategory::Coreutils,
        "Create, list, or extract tape archives",
        TAR_FLAGS,
    ),
    c(
        "gzip",
        CommandCategory::Coreutils,
        "Compress or expand files with Gzip",
        &[
            f("-d", false, "Decompress archive"),
            f("-k", false, "Keep original input file"),
        ],
    ),
    c(
        "gunzip",
        CommandCategory::Coreutils,
        "Decompress `.gz` archives",
        &[f("-k", false, "Keep compressed file")],
    ),
    c(
        "bzip2",
        CommandCategory::Coreutils,
        "Compress or decompress `.bz2` archives",
        &[f("-d", false, "Decompress archive")],
    ),
    c(
        "xz",
        CommandCategory::Coreutils,
        "Compress or decompress `.xz` archives",
        &[f("-d", false, "Decompress archive")],
    ),
    c(
        "zstd",
        CommandCategory::Coreutils,
        "Fast Zstandard compression/decompression",
        &[f("-d", false, "Decompress `.zst` file")],
    ),
    c(
        "unzip",
        CommandCategory::Coreutils,
        "Extract compressed files from ZIP archives",
        &[
            f("-d", true, "Extract files into target directory"),
            f("-l", false, "List archive contents"),
        ],
    ),
    c(
        "zip",
        CommandCategory::Coreutils,
        "Package and compress files into ZIP archive",
        &[f("-r", false, "Recurse into directories")],
    ),
    c(
        "rsync",
        CommandCategory::Coreutils,
        "Fast, versatile remote & local file copy tool",
        RSYNC_FLAGS,
    ),
    c(
        "tree",
        CommandCategory::Coreutils,
        "Display directory tree recursively",
        &[
            f("-L", true, "Max display depth of directory tree"),
            f("-a", false, "Include hidden files"),
        ],
    ),
    c(
        "du",
        CommandCategory::Coreutils,
        "Estimate file space usage",
        DU_FLAGS,
    ),
    c(
        "df",
        CommandCategory::Coreutils,
        "Report filesystem disk space usage",
        DF_FLAGS,
    ),
    c(
        "stat",
        CommandCategory::Coreutils,
        "Display file or filesystem metadata status",
        &[],
    ),
    c(
        "file",
        CommandCategory::Coreutils,
        "Determine file MIME/magic type",
        &[f("-i", false, "Output MIME type strings")],
    ),
    c(
        "diff",
        CommandCategory::Coreutils,
        "Compare files line by line",
        &[
            f("-u", false, "Output unified diff format"),
            f("-r", false, "Compare subdirectories recursively"),
        ],
    ),
    c(
        "patch",
        CommandCategory::Coreutils,
        "Apply a diff file to an original tree",
        &[f("-p1", false, "Strip one leading path slash")],
    ),
    c(
        "comm",
        CommandCategory::Coreutils,
        "Compare two sorted files line by line",
        &[],
    ),
    c(
        "paste",
        CommandCategory::Coreutils,
        "Merge lines of files horizontally",
        &[],
    ),
    c(
        "xargs",
        CommandCategory::Coreutils,
        "Build and execute command lines from stdin",
        &[
            f("-0", false, "NUL-delimited input items"),
            f("-P", true, "Run up to N processes in parallel"),
            f("-I{}", true, "Replace `{}` in arguments"),
        ],
    ),
    c(
        "tee",
        CommandCategory::Coreutils,
        "Read stdin and write to stdout and files",
        &[f(
            "-a",
            false,
            "Append to given files instead of overwriting",
        )],
    ),
    c(
        "basename",
        CommandCategory::Coreutils,
        "Strip directory and optional suffix from path",
        &[],
    ),
    c(
        "dirname",
        CommandCategory::Coreutils,
        "Strip last component from file path",
        &[],
    ),
    c(
        "realpath",
        CommandCategory::Coreutils,
        "Resolve canonicalized absolute pathname",
        &[],
    ),
    c(
        "readlink",
        CommandCategory::Coreutils,
        "Print resolved symlink or canonical filename",
        &[f("-f", false, "Canonicalize by following every symlink")],
    ),
    c(
        "mktemp",
        CommandCategory::Coreutils,
        "Create temporary file or directory safely",
        &[f("-d", false, "Create directory instead of file")],
    ),
    c(
        "dd",
        CommandCategory::Coreutils,
        "Convert and copy raw blocks/devices",
        &[],
    ),
    c(
        "md5sum",
        CommandCategory::Coreutils,
        "Compute and check MD5 message digests",
        &[f("-c", false, "Verify checksums from file")],
    ),
    c(
        "sha256sum",
        CommandCategory::Coreutils,
        "Compute and check SHA-256 digests",
        &[f("-c", false, "Verify checksums from file")],
    ),
    c(
        "base64",
        CommandCategory::Coreutils,
        "Base64 encode or decode data",
        &[f("-d", false, "Decode Base64 input")],
    ),
    c(
        "jq",
        CommandCategory::Coreutils,
        "Command-line JSON processor and filter",
        &[
            f("-r", false, "Output raw unquoted strings"),
            f("-e", false, "Set exit code from output"),
        ],
    ),
    c(
        "yq",
        CommandCategory::Coreutils,
        "Command-line YAML/JSON/TOML processor",
        &[],
    ),
    c(
        "watch",
        CommandCategory::Coreutils,
        "Execute command periodically in fullscreen view",
        &[
            f("-n", true, "Seconds between updates"),
            f("-d", false, "Highlight changes between updates"),
        ],
    ),
    c(
        "timeout",
        CommandCategory::Coreutils,
        "Run a command with a time limit",
        &[],
    ),
    c(
        "env",
        CommandCategory::Coreutils,
        "Run program in a modified environment",
        &[],
    ),
    c(
        "export",
        CommandCategory::Coreutils,
        "Export shell variable to child processes",
        &[],
    ),
    c(
        "printenv",
        CommandCategory::Coreutils,
        "Print values of specified or all environment variables",
        &[],
    ),
    c(
        "which",
        CommandCategory::Coreutils,
        "Locate a command binary in PATH",
        &[],
    ),
    c(
        "whoami",
        CommandCategory::Coreutils,
        "Print effective current username",
        &[],
    ),
    c(
        "id",
        CommandCategory::Coreutils,
        "Print real and effective user/group IDs",
        &[],
    ),
    c(
        "sudo",
        CommandCategory::Coreutils,
        "Execute command as root or another user",
        &[
            f("-u", true, "Run command as target user"),
            f("-i", false, "Simulate initial login shell"),
        ],
    ),
    c(
        "su",
        CommandCategory::Coreutils,
        "Substitute user identity",
        &[f("-l", false, "Start a full login shell")],
    ),
    c(
        "useradd",
        CommandCategory::Coreutils,
        "Create a new system user account",
        &[
            f("-m", false, "Create user home directory"),
            f("-s", true, "Set login shell"),
        ],
    ),
    c(
        "usermod",
        CommandCategory::Coreutils,
        "Modify an existing user account",
        &[f("-aG", true, "Append supplementary groups")],
    ),
    c(
        "passwd",
        CommandCategory::Coreutils,
        "Update user authentication password",
        &[],
    ),
    // --- Systemd, Kernel & Process Operations ---
    c(
        "ps",
        CommandCategory::Systemd,
        "Report snapshot of current processes",
        PS_FLAGS,
    ),
    c(
        "top",
        CommandCategory::Systemd,
        "Interactive Linux/Unix process & CPU monitor",
        &[],
    ),
    c(
        "htop",
        CommandCategory::Systemd,
        "Interactive colorized process viewer",
        &[f("-u", true, "Show processes for user")],
    ),
    c(
        "btop",
        CommandCategory::Systemd,
        "Modern resource monitor for CPU, memory & net",
        &[],
    ),
    c(
        "kill",
        CommandCategory::Systemd,
        "Send signal to process by PID",
        &[
            f("-9", false, "Send SIGKILL forcefully"),
            f("-TERM", false, "Send graceful SIGTERM"),
        ],
    ),
    c(
        "pkill",
        CommandCategory::Systemd,
        "Signal processes matched by name pattern",
        &[f("-f", false, "Match against full command line")],
    ),
    c(
        "pgrep",
        CommandCategory::Systemd,
        "Look up PIDs matched by process pattern",
        &[f("-af", false, "List full command lines and PIDs")],
    ),
    c(
        "killall",
        CommandCategory::Systemd,
        "Kill all processes matching exact command name",
        &[],
    ),
    c(
        "nice",
        CommandCategory::Systemd,
        "Run program with modified scheduling priority",
        &[f("-n", true, "Niceness adjustment value")],
    ),
    c(
        "renice",
        CommandCategory::Systemd,
        "Alter scheduling priority of running process",
        &[],
    ),
    c(
        "nohup",
        CommandCategory::Systemd,
        "Run command immune to hangups (detach output)",
        &[],
    ),
    c(
        "tmux",
        CommandCategory::Systemd,
        "Terminal multiplexer session manager",
        &[],
    ),
    c(
        "tmux new",
        CommandCategory::Systemd,
        "Create a new named tmux session",
        &[f("-s", true, "Session name")],
    ),
    c(
        "tmux ls",
        CommandCategory::Systemd,
        "List active tmux sessions",
        &[],
    ),
    c(
        "tmux attach",
        CommandCategory::Systemd,
        "Attach to an existing tmux session",
        &[f("-t", true, "Target session name")],
    ),
    c(
        "screen",
        CommandCategory::Systemd,
        "GNU screen terminal session manager",
        &[
            f("-ls", false, "List active screen sessions"),
            f("-r", true, "Reattach to detached screen"),
        ],
    ),
    c(
        "systemctl",
        CommandCategory::Systemd,
        "Control systemd system and service manager",
        SYSTEMCTL_FLAGS,
    ),
    c(
        "systemctl status",
        CommandCategory::Systemd,
        "Show runtime status of systemd unit",
        SYSTEMCTL_FLAGS,
    ),
    c(
        "systemctl start",
        CommandCategory::Systemd,
        "Start one or more systemd units",
        SYSTEMCTL_FLAGS,
    ),
    c(
        "systemctl stop",
        CommandCategory::Systemd,
        "Stop one or more systemd units",
        SYSTEMCTL_FLAGS,
    ),
    c(
        "systemctl restart",
        CommandCategory::Systemd,
        "Restart one or more systemd units",
        SYSTEMCTL_FLAGS,
    ),
    c(
        "systemctl reload",
        CommandCategory::Systemd,
        "Reload service configuration in-place",
        SYSTEMCTL_FLAGS,
    ),
    c(
        "systemctl enable",
        CommandCategory::Systemd,
        "Enable unit to start on boot",
        &[f("--now", false, "Also start the unit immediately")],
    ),
    c(
        "systemctl disable",
        CommandCategory::Systemd,
        "Disable unit from starting on boot",
        &[f("--now", false, "Also stop the unit immediately")],
    ),
    c(
        "systemctl list-units",
        CommandCategory::Systemd,
        "List active loaded systemd units",
        &[f("--failed", false, "Show only failed units")],
    ),
    c(
        "systemctl daemon-reload",
        CommandCategory::Systemd,
        "Reload systemd unit configuration files",
        &[],
    ),
    c(
        "journalctl",
        CommandCategory::Systemd,
        "Query systemd journal logs",
        JOURNALCTL_FLAGS,
    ),
    c(
        "service",
        CommandCategory::Systemd,
        "Run SysV init script service actions",
        &[],
    ),
    c(
        "uname",
        CommandCategory::Systemd,
        "Print kernel and machine system information",
        &[f("-a", false, "Print all system information fields")],
    ),
    c(
        "uptime",
        CommandCategory::Systemd,
        "Tell how long the system has been running",
        &[],
    ),
    c(
        "free",
        CommandCategory::Systemd,
        "Display amount of free and used memory",
        &[
            f("-h", false, "Show output in human-readable units"),
            f("-m", false, "Display memory in mebibytes"),
        ],
    ),
    c(
        "vmstat",
        CommandCategory::Systemd,
        "Report virtual memory and CPU statistics",
        &[],
    ),
    c(
        "iostat",
        CommandCategory::Systemd,
        "Report CPU and storage I/O statistics",
        &[f("-xz", false, "Extended stats omitting idle devices")],
    ),
    c(
        "dmesg",
        CommandCategory::Systemd,
        "Print or control kernel ring buffer messages",
        &[
            f("-T", false, "Print human-readable timestamps"),
            f("-w", false, "Wait and follow new kernel messages"),
        ],
    ),
    c(
        "lsblk",
        CommandCategory::Systemd,
        "List block storage devices & partitions",
        &[f("-f", false, "Output filesystem types and UUIDs")],
    ),
    c(
        "mount",
        CommandCategory::Systemd,
        "Mount filesystems or display current mounts",
        &[f("-o", true, "Comma-separated mount options")],
    ),
    c(
        "umount",
        CommandCategory::Systemd,
        "Unmount mounted filesystems",
        &[],
    ),
    c(
        "crontab",
        CommandCategory::Systemd,
        "Maintain per-user scheduled cron tables",
        &[
            f("-l", false, "Display current crontab"),
            f("-e", false, "Edit current crontab"),
        ],
    ),
    c(
        "sysctl",
        CommandCategory::Systemd,
        "Inspect and configure kernel parameters at runtime",
        &[f("-p", false, "Load settings from /etc/sysctl.conf")],
    ),
    c(
        "timedatectl",
        CommandCategory::Systemd,
        "Inspect and change system clock & timezone",
        &[],
    ),
    c(
        "hostnamectl",
        CommandCategory::Systemd,
        "Query and update system hostname",
        &[],
    ),
    c(
        "ulimit",
        CommandCategory::Systemd,
        "Inspect or modify shell process resource limits",
        &[
            f("-a", false, "Report all current resource limits"),
            f("-n", true, "Max open file descriptors"),
        ],
    ),
    // --- Networking & TLS ---
    c(
        "lsof",
        CommandCategory::Networking,
        "List open files, sockets, and listening ports",
        LSOF_FLAGS,
    ),
    c(
        "ss",
        CommandCategory::Networking,
        "Inspect active TCP/UDP sockets quickly",
        SS_FLAGS,
    ),
    c(
        "netstat",
        CommandCategory::Networking,
        "Display network connections & routing tables",
        &[f("-tulpn", false, "Listening ports and owning PIDs")],
    ),
    c(
        "ip",
        CommandCategory::Networking,
        "Show/manipulate Linux routing, interfaces & tunnels",
        &[],
    ),
    c(
        "ip addr",
        CommandCategory::Networking,
        "Show or modify interface IP addresses",
        &[],
    ),
    c(
        "ip route",
        CommandCategory::Networking,
        "Show or configure kernel routing table",
        &[],
    ),
    c(
        "ip link",
        CommandCategory::Networking,
        "Show or configure network interface state",
        &[],
    ),
    c(
        "ifconfig",
        CommandCategory::Networking,
        "Inspect or configure network interfaces",
        &[],
    ),
    c(
        "ping",
        CommandCategory::Networking,
        "Send ICMP ECHO_REQUEST packets to network host",
        &[f("-c", true, "Stop after sending N echo packets")],
    ),
    c(
        "traceroute",
        CommandCategory::Networking,
        "Print route hops packets take to host",
        &[f("-n", false, "Do not resolve numeric hop addresses")],
    ),
    c(
        "mtr",
        CommandCategory::Networking,
        "Interactive live ping + traceroute diagnostic",
        &[f("-n", false, "Numeric IP output without DNS lookup")],
    ),
    c(
        "dig",
        CommandCategory::Networking,
        "Perform DNS lookup queries",
        &[f("+short", false, "Provide concise DNS answer output")],
    ),
    c(
        "nslookup",
        CommandCategory::Networking,
        "Query internet name servers interactively",
        &[],
    ),
    c(
        "host",
        CommandCategory::Networking,
        "DNS lookup utility",
        &[],
    ),
    c(
        "whois",
        CommandCategory::Networking,
        "Query domain registration & ASN WHOIS database",
        &[],
    ),
    c(
        "curl",
        CommandCategory::Networking,
        "Transfer data over HTTP/HTTPS/FTP URLs",
        CURL_FLAGS,
    ),
    c(
        "wget",
        CommandCategory::Networking,
        "Non-interactive HTTP/FTP file downloader",
        &[
            f("-O", true, "Write document to FILE"),
            f("-q", false, "Quiet output"),
        ],
    ),
    c(
        "nc",
        CommandCategory::Networking,
        "Arbitrary TCP/UDP connections and port scans",
        &[
            f("-zv", false, "Zero-I/O port scan verbosely"),
            f("-l", false, "Listen mode for inbound connects"),
        ],
    ),
    c(
        "socat",
        CommandCategory::Networking,
        "Multipurpose bidirectional data relay",
        &[],
    ),
    c(
        "tcpdump",
        CommandCategory::Networking,
        "Capture and inspect packets on network interface",
        &[
            f("-i", true, "Network interface name (or `any`)"),
            f("-w", true, "Write raw packets to pcap file"),
            f("-nn", false, "Do not convert protocol/port numbers"),
        ],
    ),
    c(
        "nmap",
        CommandCategory::Networking,
        "Network exploration and port scanning tool",
        &[
            f("-sV", false, "Probe open ports for service versions"),
            f("-Pn", false, "Skip host discovery ping"),
        ],
    ),
    c(
        "iptables",
        CommandCategory::Networking,
        "Administer IPv4 netfilter firewall rules",
        &[
            f("-L", false, "List active chains and rules"),
            f("-n", false, "Numeric IP and port output"),
        ],
    ),
    c(
        "nft",
        CommandCategory::Networking,
        "Administer nftables kernel firewall rulesets",
        &[],
    ),
    c(
        "ufw",
        CommandCategory::Networking,
        "Manage uncomplicated firewall rules",
        &[],
    ),
    c(
        "firewall-cmd",
        CommandCategory::Networking,
        "Command-line firewalld rule manager",
        &[
            f("--list-all", false, "Show active zone rules"),
            f("--reload", false, "Reload firewall rules"),
        ],
    ),
    c(
        "nmcli",
        CommandCategory::Networking,
        "Control NetworkManager connections from CLI",
        &[],
    ),
    c(
        "ethtool",
        CommandCategory::Networking,
        "Query or control NIC driver and link speed",
        &[],
    ),
    c(
        "resolvectl",
        CommandCategory::Networking,
        "Inspect systemd-resolved DNS status",
        &[],
    ),
    c(
        "openssl s_client",
        CommandCategory::Networking,
        "Debug TLS handshake & server certificate chain",
        &[
            f("-connect", true, "Host:port target to dial"),
            f("-servername", true, "SNI hostname override"),
        ],
    ),
    c(
        "openssl x509",
        CommandCategory::Networking,
        "Inspect and decode X.509 certificates",
        &[
            f("-noout", false, "Prevent PEM output"),
            f("-text", false, "Print full parsed certificate fields"),
        ],
    ),
    // --- SSH & Secure Transfer ---
    c(
        "ssh",
        CommandCategory::Ssh,
        "OpenSSH remote shell client & port forwarder",
        SSH_FLAGS,
    ),
    c(
        "ssh-keygen",
        CommandCategory::Ssh,
        "Generate and manage SSH authentication keypairs",
        &[
            f("-t", true, "Key type (ed25519, rsa, ecdsa)"),
            f("-f", true, "Output private key file path"),
            f("-C", true, "Key comment label"),
        ],
    ),
    c(
        "ssh-copy-id",
        CommandCategory::Ssh,
        "Install local SSH public key on remote host",
        &[f("-i", true, "Public key file path")],
    ),
    c(
        "ssh-add",
        CommandCategory::Ssh,
        "Add private key identities to SSH agent",
        &[f("-l", false, "List fingerprints currently in agent")],
    ),
    c(
        "ssh-agent",
        CommandCategory::Ssh,
        "Authentication agent holding SSH private keys",
        &[],
    ),
    c(
        "ssh-keyscan",
        CommandCategory::Ssh,
        "Gather SSH host public keys from servers",
        &[],
    ),
    c(
        "sftp",
        CommandCategory::Ssh,
        "Interactive SSH file transfer client",
        &[
            f("-P", true, "Connect port number"),
            f("-i", true, "Identity key file"),
        ],
    ),
    c(
        "scp",
        CommandCategory::Ssh,
        "Securely copy files over SSH",
        SCP_FLAGS,
    ),
    c(
        "mosh",
        CommandCategory::Ssh,
        "Roaming-friendly mobile shell over UDP/SSH",
        &[],
    ),
    c(
        "autossh",
        CommandCategory::Ssh,
        "Automatically monitor and restart SSH tunnels",
        &[],
    ),
    // --- Git ---
    c(
        "git",
        CommandCategory::Git,
        "Distributed version control system",
        &[],
    ),
    c(
        "git status",
        CommandCategory::Git,
        "Show working tree status",
        &[f("-s", false, "Give output in short format")],
    ),
    c(
        "git diff",
        CommandCategory::Git,
        "Show changes between commits, index, and tree",
        GIT_DIFF_FLAGS,
    ),
    c(
        "git add",
        CommandCategory::Git,
        "Add file contents to staging index",
        &[
            f("-A", false, "Stage all new, modified, and deleted files"),
            f("-p", false, "Interactively stage hunks"),
        ],
    ),
    c(
        "git commit",
        CommandCategory::Git,
        "Record staged changes to the repository",
        GIT_COMMIT_FLAGS,
    ),
    c(
        "git push",
        CommandCategory::Git,
        "Update remote refs along with associated objects",
        GIT_PUSH_FLAGS,
    ),
    c(
        "git pull",
        CommandCategory::Git,
        "Fetch from and integrate remote branch",
        &[f(
            "--rebase",
            false,
            "Reapply local commits on top of upstream",
        )],
    ),
    c(
        "git fetch",
        CommandCategory::Git,
        "Download objects and refs from another repo",
        &[
            f("--all", false, "Fetch all configured remotes"),
            f("--prune", false, "Remove stale remote-tracking branches"),
        ],
    ),
    c(
        "git checkout",
        CommandCategory::Git,
        "Switch branches or restore working tree files",
        &[f("-b", true, "Create and check out new branch")],
    ),
    c(
        "git switch",
        CommandCategory::Git,
        "Switch branches cleanly",
        &[f("-c", true, "Create and switch to new branch")],
    ),
    c(
        "git branch",
        CommandCategory::Git,
        "List, create, or delete branches",
        GIT_BRANCH_FLAGS,
    ),
    c(
        "git merge",
        CommandCategory::Git,
        "Join two or more development histories",
        &[f("--no-ff", false, "Always create a merge commit")],
    ),
    c(
        "git rebase",
        CommandCategory::Git,
        "Reapply commits on top of another base",
        &[
            f("-i", true, "Interactive rebase starting from ref"),
            f("--continue", false, "Continue after resolving conflicts"),
        ],
    ),
    c(
        "git log",
        CommandCategory::Git,
        "Show commit logs",
        GIT_LOG_FLAGS,
    ),
    c(
        "git show",
        CommandCategory::Git,
        "Show commit, tag, or blob objects",
        &[f("--stat", false, "Show summary of changed files")],
    ),
    c(
        "git stash",
        CommandCategory::Git,
        "Stash changes in a dirty working directory",
        &[f("-u", false, "Include untracked files")],
    ),
    c(
        "git stash pop",
        CommandCategory::Git,
        "Apply latest stashed changes and drop stash",
        &[],
    ),
    c(
        "git stash list",
        CommandCategory::Git,
        "List all saved stashes",
        &[],
    ),
    c(
        "git reset",
        CommandCategory::Git,
        "Reset current HEAD to specified state",
        GIT_RESET_FLAGS,
    ),
    c(
        "git restore",
        CommandCategory::Git,
        "Restore working tree or staged files",
        &[f("--staged", false, "Unstage specified file(s)")],
    ),
    c(
        "git revert",
        CommandCategory::Git,
        "Create new commit undoing a prior commit",
        &[f(
            "--no-commit",
            false,
            "Apply inverse patch without committing",
        )],
    ),
    c(
        "git cherry-pick",
        CommandCategory::Git,
        "Apply changes introduced by specific commits",
        &[],
    ),
    c(
        "git tag",
        CommandCategory::Git,
        "Create, list, or delete Git tags",
        &[f("-a", true, "Create annotated tag object")],
    ),
    c(
        "git remote",
        CommandCategory::Git,
        "Manage tracked remote repositories",
        &[f("-v", false, "Show remote URLs after name")],
    ),
    c(
        "git clone",
        CommandCategory::Git,
        "Clone repository into a new directory",
        &[f("--depth", true, "Shallow clone truncated to N commits")],
    ),
    c(
        "git init",
        CommandCategory::Git,
        "Initialize an empty Git repository",
        &[],
    ),
    c(
        "git clean",
        CommandCategory::Git,
        "Remove untracked files from working tree",
        &[
            f("-fd", false, "Remove untracked files and directories"),
            f("-n", false, "Dry-run showing files that would be deleted"),
        ],
    ),
    c(
        "git worktree",
        CommandCategory::Git,
        "Manage multiple linked working trees",
        &[],
    ),
    c(
        "git bisect",
        CommandCategory::Git,
        "Use binary search to find commit causing bug",
        &[],
    ),
    c(
        "git blame",
        CommandCategory::Git,
        "Annotate each line with commit & author",
        &[],
    ),
    c(
        "git reflog",
        CommandCategory::Git,
        "Inspect reference log of HEAD movements",
        &[],
    ),
    c(
        "git submodule",
        CommandCategory::Git,
        "Initialize, update, or inspect submodules",
        &[f("--recursive", false, "Recurse into nested submodules")],
    ),
    // --- Docker & Containers ---
    c(
        "docker",
        CommandCategory::Docker,
        "Docker container engine CLI",
        &[],
    ),
    c(
        "docker ps",
        CommandCategory::Docker,
        "List running or all containers",
        DOCKER_PS_FLAGS,
    ),
    c(
        "docker images",
        CommandCategory::Docker,
        "List locally cached container images",
        &[f("-a", false, "Show intermediate images too")],
    ),
    c(
        "docker run",
        CommandCategory::Docker,
        "Create and run a new container from image",
        DOCKER_RUN_FLAGS,
    ),
    c(
        "docker exec",
        CommandCategory::Docker,
        "Execute a command inside a running container",
        &[f("-it", false, "Interactive TTY session")],
    ),
    c(
        "docker logs",
        CommandCategory::Docker,
        "Fetch logs from a container",
        DOCKER_LOGS_FLAGS,
    ),
    c(
        "docker build",
        CommandCategory::Docker,
        "Build container image from a Dockerfile",
        DOCKER_BUILD_FLAGS,
    ),
    c(
        "docker pull",
        CommandCategory::Docker,
        "Download an image from a container registry",
        &[],
    ),
    c(
        "docker push",
        CommandCategory::Docker,
        "Upload an image to a container registry",
        &[],
    ),
    c(
        "docker stop",
        CommandCategory::Docker,
        "Gracefully stop running container(s)",
        &[f("-t", true, "Seconds to wait before SIGKILL")],
    ),
    c(
        "docker start",
        CommandCategory::Docker,
        "Start one or more stopped containers",
        &[],
    ),
    c(
        "docker restart",
        CommandCategory::Docker,
        "Restart one or more containers",
        &[],
    ),
    c(
        "docker rm",
        CommandCategory::Docker,
        "Remove one or more containers",
        &[f("-f", false, "Force remove running container")],
    ),
    c(
        "docker rmi",
        CommandCategory::Docker,
        "Remove one or more local images",
        &[],
    ),
    c(
        "docker inspect",
        CommandCategory::Docker,
        "Display low-level JSON metadata for objects",
        &[],
    ),
    c(
        "docker stats",
        CommandCategory::Docker,
        "Live stream of container CPU/memory/IO usage",
        &[f("--no-stream", false, "Print first snapshot and exit")],
    ),
    c(
        "docker cp",
        CommandCategory::Docker,
        "Copy files between container and host filesystem",
        &[],
    ),
    c(
        "docker tag",
        CommandCategory::Docker,
        "Create a target tag referring to source image",
        &[],
    ),
    c(
        "docker login",
        CommandCategory::Docker,
        "Authenticate with a container registry",
        &[],
    ),
    c(
        "docker compose up",
        CommandCategory::Docker,
        "Create and start multi-container services",
        DOCKER_COMPOSE_UP_FLAGS,
    ),
    c(
        "docker compose down",
        CommandCategory::Docker,
        "Stop and remove Compose containers & networks",
        &[f(
            "-v",
            false,
            "Also remove named volumes declared in Compose",
        )],
    ),
    c(
        "docker compose ps",
        CommandCategory::Docker,
        "List containers for the Compose project",
        &[],
    ),
    c(
        "docker compose logs",
        CommandCategory::Docker,
        "View aggregated output from Compose services",
        DOCKER_LOGS_FLAGS,
    ),
    c(
        "docker compose exec",
        CommandCategory::Docker,
        "Execute command inside Compose service container",
        &[],
    ),
    c(
        "docker compose build",
        CommandCategory::Docker,
        "Build or rebuild Compose service images",
        &[],
    ),
    c(
        "docker system prune",
        CommandCategory::Docker,
        "Remove unused containers, networks & dangling images",
        &[
            f("-a", false, "Remove all unused images too"),
            f("-f", false, "Do not prompt for confirmation"),
        ],
    ),
    c(
        "docker network ls",
        CommandCategory::Docker,
        "List configured Docker networks",
        &[],
    ),
    c(
        "docker volume ls",
        CommandCategory::Docker,
        "List configured Docker volumes",
        &[],
    ),
    // --- Kubernetes & Helm ---
    c(
        "kubectl",
        CommandCategory::Kubernetes,
        "Control Kubernetes clusters from the CLI",
        &[],
    ),
    c(
        "kubectl get pods",
        CommandCategory::Kubernetes,
        "List Pods in namespace or cluster",
        KUBECTL_GET_FLAGS,
    ),
    c(
        "kubectl get svc",
        CommandCategory::Kubernetes,
        "List Kubernetes Services",
        KUBECTL_GET_FLAGS,
    ),
    c(
        "kubectl get nodes",
        CommandCategory::Kubernetes,
        "List cluster worker & control-plane nodes",
        KUBECTL_GET_FLAGS,
    ),
    c(
        "kubectl get deploy",
        CommandCategory::Kubernetes,
        "List Kubernetes Deployments",
        KUBECTL_GET_FLAGS,
    ),
    c(
        "kubectl get ns",
        CommandCategory::Kubernetes,
        "List Kubernetes Namespaces",
        &[],
    ),
    c(
        "kubectl get events",
        CommandCategory::Kubernetes,
        "List recent cluster events",
        &[f(
            "--sort-by",
            true,
            "Sort field (e.g. .metadata.creationTimestamp)",
        )],
    ),
    c(
        "kubectl get ingress",
        CommandCategory::Kubernetes,
        "List Kubernetes Ingress resources",
        KUBECTL_GET_FLAGS,
    ),
    c(
        "kubectl describe",
        CommandCategory::Kubernetes,
        "Show detailed state & events of resource",
        &[f("-n", true, "Target namespace")],
    ),
    c(
        "kubectl logs",
        CommandCategory::Kubernetes,
        "Print or stream logs from Pod container",
        KUBECTL_LOGS_FLAGS,
    ),
    c(
        "kubectl exec",
        CommandCategory::Kubernetes,
        "Execute interactive command inside Pod",
        KUBECTL_EXEC_FLAGS,
    ),
    c(
        "kubectl apply",
        CommandCategory::Kubernetes,
        "Apply declarative YAML/JSON configuration",
        KUBECTL_APPLY_FLAGS,
    ),
    c(
        "kubectl delete",
        CommandCategory::Kubernetes,
        "Delete cluster resources by file or name",
        &[
            f("-n", true, "Target namespace"),
            f("-f", true, "Manifest file path"),
        ],
    ),
    c(
        "kubectl edit",
        CommandCategory::Kubernetes,
        "Edit live cluster resource in $EDITOR",
        &[f("-n", true, "Target namespace")],
    ),
    c(
        "kubectl scale",
        CommandCategory::Kubernetes,
        "Set new replica size for Deployment/StatefulSet",
        &[f("--replicas", true, "Desired replica count")],
    ),
    c(
        "kubectl rollout status",
        CommandCategory::Kubernetes,
        "Watch rollout status until completion",
        &[f("-n", true, "Target namespace")],
    ),
    c(
        "kubectl rollout restart",
        CommandCategory::Kubernetes,
        "Restart pods in Deployment/DaemonSet/StatefulSet",
        &[f("-n", true, "Target namespace")],
    ),
    c(
        "kubectl rollout undo",
        CommandCategory::Kubernetes,
        "Roll back a previous Deployment revision",
        &[f("-n", true, "Target namespace")],
    ),
    c(
        "kubectl port-forward",
        CommandCategory::Kubernetes,
        "Forward local ports to Pod or Service",
        &[f("-n", true, "Target namespace")],
    ),
    c(
        "kubectl cp",
        CommandCategory::Kubernetes,
        "Copy files between local machine and Pod",
        &[f("-n", true, "Target namespace")],
    ),
    c(
        "kubectl top pods",
        CommandCategory::Kubernetes,
        "Show CPU and memory consumption per Pod",
        &[
            f("-n", true, "Target namespace"),
            f("-A", false, "All namespaces"),
        ],
    ),
    c(
        "kubectl top nodes",
        CommandCategory::Kubernetes,
        "Show CPU and memory consumption per Node",
        &[],
    ),
    c(
        "kubectl config get-contexts",
        CommandCategory::Kubernetes,
        "Display configured kubeconfig contexts",
        &[],
    ),
    c(
        "kubectl config use-context",
        CommandCategory::Kubernetes,
        "Switch active kubeconfig context",
        &[],
    ),
    c(
        "helm",
        CommandCategory::Kubernetes,
        "Kubernetes package & chart manager",
        &[],
    ),
    c(
        "helm list",
        CommandCategory::Kubernetes,
        "List deployed Helm releases",
        &[f("-A", false, "List across all namespaces")],
    ),
    c(
        "helm install",
        CommandCategory::Kubernetes,
        "Install a Kubernetes Helm chart",
        &[
            f("-n", true, "Target namespace"),
            f("--create-namespace", false, "Create namespace if missing"),
        ],
    ),
    c(
        "helm upgrade",
        CommandCategory::Kubernetes,
        "Upgrade an existing Helm release",
        &[
            f("--install", false, "Install release if not already present"),
            f("-n", true, "Target namespace"),
        ],
    ),
    c(
        "helm uninstall",
        CommandCategory::Kubernetes,
        "Uninstall a Helm release from cluster",
        &[f("-n", true, "Target namespace")],
    ),
    c(
        "helm repo update",
        CommandCategory::Kubernetes,
        "Fetch latest index metadata from chart repos",
        &[],
    ),
    // --- Language Toolchains & Package Managers ---
    c(
        "cargo",
        CommandCategory::Toolchain,
        "Rust package manager and build tool",
        &[],
    ),
    c(
        "cargo build",
        CommandCategory::Toolchain,
        "Compile Cargo workspace or package",
        CARGO_BUILD_FLAGS,
    ),
    c(
        "cargo test",
        CommandCategory::Toolchain,
        "Execute Rust unit and integration tests",
        CARGO_TEST_FLAGS,
    ),
    c(
        "cargo check",
        CommandCategory::Toolchain,
        "Type-check Rust code without linking",
        &[
            f("--workspace", false, "Check all workspace members"),
            f("--all-targets", false, "Check tests/examples/bins"),
        ],
    ),
    c(
        "cargo clippy",
        CommandCategory::Toolchain,
        "Run Rust Clippy lint diagnostics",
        CARGO_CLIPPY_FLAGS,
    ),
    c(
        "cargo fmt",
        CommandCategory::Toolchain,
        "Format Rust code with rustfmt",
        &[
            f("--all", false, "Format entire workspace"),
            f("-- --check", false, "Fail if formatting diffs exist"),
        ],
    ),
    c(
        "cargo run",
        CommandCategory::Toolchain,
        "Build and execute binary target",
        &[
            f("-p", true, "Package to run"),
            f("--release", false, "Run optimized release binary"),
        ],
    ),
    c(
        "cargo add",
        CommandCategory::Toolchain,
        "Add dependency to Cargo.toml",
        &[f("--dev", false, "Add as dev-dependency")],
    ),
    c(
        "cargo update",
        CommandCategory::Toolchain,
        "Update Cargo.lock dependencies",
        &[],
    ),
    c(
        "cargo doc",
        CommandCategory::Toolchain,
        "Generate local Rust API documentation",
        &[f("--open", false, "Open generated docs in browser")],
    ),
    c(
        "cargo bench",
        CommandCategory::Toolchain,
        "Run benchmark targets",
        &[],
    ),
    c(
        "cargo tree",
        CommandCategory::Toolchain,
        "Display transitive dependency graph",
        &[f("-i", true, "Invert tree to inspect dependents")],
    ),
    c(
        "rustup",
        CommandCategory::Toolchain,
        "Manage Rust toolchains and targets",
        &[],
    ),
    c(
        "rustup update",
        CommandCategory::Toolchain,
        "Update installed Rust toolchains",
        &[],
    ),
    c(
        "npm",
        CommandCategory::Toolchain,
        "Node.js package manager",
        &[],
    ),
    c(
        "npm install",
        CommandCategory::Toolchain,
        "Install Node package dependencies",
        NPM_INSTALL_FLAGS,
    ),
    c(
        "npm run",
        CommandCategory::Toolchain,
        "Execute script defined in package.json",
        &[],
    ),
    c(
        "npm test",
        CommandCategory::Toolchain,
        "Run test script from package.json",
        &[],
    ),
    c(
        "npx",
        CommandCategory::Toolchain,
        "Execute package binary without global install",
        &[],
    ),
    c(
        "pnpm",
        CommandCategory::Toolchain,
        "Fast disk-efficient Node.js package manager",
        &[],
    ),
    c(
        "yarn",
        CommandCategory::Toolchain,
        "JavaScript dependency & workspace manager",
        &[],
    ),
    c(
        "node",
        CommandCategory::Toolchain,
        "Execute Node.js JavaScript runtime",
        &[],
    ),
    c(
        "bun",
        CommandCategory::Toolchain,
        "Fast JavaScript/TypeScript runtime & bundler",
        &[],
    ),
    c(
        "deno",
        CommandCategory::Toolchain,
        "Secure TypeScript/JavaScript runtime",
        &[],
    ),
    c(
        "python3",
        CommandCategory::Toolchain,
        "Run Python 3 interpreter",
        &[
            f("-m", true, "Run library module as a script"),
            f("-c", true, "Execute inline Python statement"),
        ],
    ),
    c(
        "pip",
        CommandCategory::Toolchain,
        "Python package installer CLI",
        &[],
    ),
    c(
        "pip install",
        CommandCategory::Toolchain,
        "Install Python packages",
        &[
            f("-r", true, "Install packages from requirements file"),
            f("-U", false, "Upgrade packages to latest version"),
        ],
    ),
    c(
        "uv",
        CommandCategory::Toolchain,
        "Ultra-fast Rust-powered Python package & venv tool",
        &[],
    ),
    c(
        "pytest",
        CommandCategory::Toolchain,
        "Run Python unit & integration test suite",
        &[
            f("-q", false, "Decrease test verbosity"),
            f("-k", true, "Only run tests matching substring"),
        ],
    ),
    c("go", CommandCategory::Toolchain, "Go toolchain CLI", &[]),
    c(
        "go build",
        CommandCategory::Toolchain,
        "Compile Go packages and binaries",
        &[],
    ),
    c(
        "go test",
        CommandCategory::Toolchain,
        "Run Go test suite",
        &[
            f("-v", false, "Verbose test output"),
            f("-race", false, "Enable data race detector"),
        ],
    ),
    c(
        "go mod tidy",
        CommandCategory::Toolchain,
        "Synchronize go.mod and go.sum with imports",
        &[],
    ),
    c(
        "make",
        CommandCategory::Toolchain,
        "Execute GNU Make build targets",
        &[f("-j", true, "Run N recipes in parallel")],
    ),
    c(
        "cmake",
        CommandCategory::Toolchain,
        "Cross-platform build system generator",
        &[],
    ),
    c(
        "apt",
        CommandCategory::Toolchain,
        "Debian/Ubuntu package manager",
        APT_FLAGS,
    ),
    c(
        "apt update",
        CommandCategory::Toolchain,
        "Refresh APT package repository index",
        &[],
    ),
    c(
        "apt upgrade",
        CommandCategory::Toolchain,
        "Upgrade all installed APT packages",
        APT_FLAGS,
    ),
    c(
        "apt install",
        CommandCategory::Toolchain,
        "Install APT packages",
        APT_FLAGS,
    ),
    c(
        "apt remove",
        CommandCategory::Toolchain,
        "Remove installed APT packages",
        APT_FLAGS,
    ),
    c(
        "dnf",
        CommandCategory::Toolchain,
        "Fedora/RHEL package manager",
        &[f("-y", false, "Assume yes to prompts")],
    ),
    c(
        "yum",
        CommandCategory::Toolchain,
        "Legacy RHEL/CentOS package manager",
        &[f("-y", false, "Assume yes to prompts")],
    ),
    c(
        "pacman",
        CommandCategory::Toolchain,
        "Arch Linux package manager",
        &[f("-Syu", false, "Sync & full system upgrade")],
    ),
    c(
        "apk",
        CommandCategory::Toolchain,
        "Alpine Linux package manager",
        &[],
    ),
    c(
        "brew",
        CommandCategory::Toolchain,
        "Homebrew macOS & Linux package manager",
        &[],
    ),
    c(
        "brew install",
        CommandCategory::Toolchain,
        "Install formula or cask with Homebrew",
        &[],
    ),
    c(
        "brew upgrade",
        CommandCategory::Toolchain,
        "Upgrade outdated Homebrew formulae",
        &[],
    ),
];

/// Read-only handle exposing KazeTerm's built-in CLI command and flag dictionary.
#[derive(Debug, Default, Clone, Copy)]
pub struct CommandDictionary;

impl CommandDictionary {
    /// Return the full built-in static catalog.
    pub fn builtin() -> &'static [CommandSpec] {
        BUILTIN_COMMANDS
    }

    /// Total number of commands and subcommands in the built-in catalog.
    pub fn len() -> usize {
        BUILTIN_COMMANDS.len()
    }

    /// Return `true` only if the catalog has zero entries (never true for the built-in slice).
    pub fn is_empty() -> bool {
        BUILTIN_COMMANDS.is_empty()
    }

    /// Look up an exact normalized command or subcommand entry (`"git commit"`).
    pub fn find_exact(command: &str) -> Option<&'static CommandSpec> {
        let needle = command.trim();
        if needle.is_empty() {
            return None;
        }
        BUILTIN_COMMANDS
            .iter()
            .find(|spec| spec.command.eq_ignore_ascii_case(needle))
    }

    /// Look up flags for `command`, falling back from subcommand (`"git commit"`) to root (`"git"`).
    pub fn flags_for_command(command: &str) -> &'static [FlagSpec] {
        let trimmed = command.trim();
        if let Some(exact) = Self::find_exact(trimmed)
            && !exact.flags.is_empty()
        {
            return exact.flags;
        }
        if let Some(root) = trimmed.split_whitespace().next()
            && let Some(root_spec) = Self::find_exact(root)
        {
            return root_spec.flags;
        }
        &[]
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn builtin_dictionary_has_220_plus_unique_valid_entries_and_flags() {
        assert!(
            CommandDictionary::len() >= 220,
            "expected >= 220 commands, got {}",
            CommandDictionary::len()
        );
        assert!(!CommandDictionary::is_empty());

        let mut seen = HashSet::new();
        for spec in CommandDictionary::builtin() {
            assert!(!spec.command.trim().is_empty());
            assert!(
                seen.insert(spec.command),
                "duplicate command entry in BUILTIN_COMMANDS: {}",
                spec.command
            );
            assert!(
                !spec.summary.trim().is_empty(),
                "empty summary for {}",
                spec.command
            );
            for flag in spec.flags {
                assert!(
                    !flag.flag.trim().is_empty(),
                    "empty flag in {}",
                    spec.command
                );
                assert!(
                    !flag.description.trim().is_empty(),
                    "empty flag description for {} {}",
                    spec.command,
                    flag.flag
                );
            }
        }

        // Verify multi-word and root flag lookup.
        let tar_flags = CommandDictionary::flags_for_command("tar");
        assert!(tar_flags.iter().any(|fl| fl.flag == "-xzvf"));

        let git_commit_flags = CommandDictionary::flags_for_command("git commit");
        assert!(git_commit_flags.iter().any(|fl| fl.flag == "--amend"));
        assert!(CommandDictionary::find_exact("kubectl get pods").is_some());
        assert!(CommandDictionary::find_exact("docker compose up").is_some());
    }
}
