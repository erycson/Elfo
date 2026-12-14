//! `--help`, `--version` and the unknown command, as Docker answers them.

/// Every command: its name, what follows it and what it does.
const COMMANDS: &[(&str, &str, &str)] = &[
    (
        "run",
        "[OPTIONS] IMAGE [COMMAND] [ARG...]",
        "Create and run a new container from an image",
    ),
    (
        "exec",
        "[OPTIONS] CONTAINER COMMAND [ARG...]",
        "Execute a command in a running container",
    ),
    ("ps", "[OPTIONS]", "List containers"),
    (
        "build",
        "[OPTIONS] PATH | URL | -",
        "Build an image from a Dockerfile",
    ),
    (
        "pull",
        "[OPTIONS] NAME[:TAG|@DIGEST]",
        "Download an image from a registry",
    ),
    (
        "push",
        "[OPTIONS] NAME[:TAG]",
        "Upload an image to a registry",
    ),
    ("images", "[OPTIONS] [REPOSITORY[:TAG]]", "List images"),
    ("login", "[OPTIONS] [SERVER]", "Authenticate to a registry"),
    ("logout", "[SERVER]", "Log out from a registry"),
    ("search", "[OPTIONS] TERM", "Search Docker Hub for images"),
    ("version", "[OPTIONS]", "Show the version information"),
    ("info", "[OPTIONS]", "Display system-wide information"),
    (
        "attach",
        "[OPTIONS] CONTAINER",
        "Attach the terminal to a running container",
    ),
    (
        "commit",
        "[OPTIONS] CONTAINER [REPOSITORY[:TAG]]",
        "Create an image from a container's changes",
    ),
    (
        "compose",
        "[OPTIONS] COMMAND",
        "Run multi-container applications",
    ),
    (
        "cp",
        "[OPTIONS] CONTAINER:SRC_PATH DEST_PATH",
        "Copy files between a container and the host",
    ),
    (
        "create",
        "[OPTIONS] IMAGE [COMMAND] [ARG...]",
        "Create a new container",
    ),
    (
        "diff",
        "CONTAINER",
        "Show the changes in a container's file system",
    ),
    ("events", "[OPTIONS]", "Get real time events"),
    (
        "export",
        "[OPTIONS] CONTAINER",
        "Export a container's file system as a tar archive",
    ),
    ("history", "[OPTIONS] IMAGE", "Show the history of an image"),
    (
        "import",
        "[OPTIONS] file|URL|- [REPOSITORY[:TAG]]",
        "Create an image from a tar archive",
    ),
    (
        "inspect",
        "[OPTIONS] NAME|ID...",
        "Show low-level information on objects",
    ),
    ("kill", "[OPTIONS] CONTAINER...", "Kill running containers"),
    ("load", "[OPTIONS]", "Load an image from a tar archive"),
    (
        "logs",
        "[OPTIONS] CONTAINER",
        "Fetch the logs of a container",
    ),
    (
        "network",
        "COMMAND",
        "Manage networks: create, ls, inspect, rm, prune, connect, disconnect",
    ),
    ("pause", "CONTAINER...", "Pause the processes of containers"),
    (
        "port",
        "CONTAINER [PRIVATE_PORT[/PROTO]]",
        "List the port mappings of a container",
    ),
    ("rename", "CONTAINER NEW_NAME", "Rename a container"),
    ("restart", "[OPTIONS] CONTAINER...", "Restart containers"),
    ("rm", "[OPTIONS] CONTAINER...", "Remove containers"),
    ("rmi", "[OPTIONS] IMAGE...", "Remove images"),
    ("save", "[OPTIONS] IMAGE...", "Save images to a tar archive"),
    (
        "start",
        "[OPTIONS] CONTAINER...",
        "Start stopped containers",
    ),
    (
        "stats",
        "[OPTIONS] [CONTAINER...]",
        "Show the resources containers use",
    ),
    ("stop", "[OPTIONS] CONTAINER...", "Stop running containers"),
    ("system", "COMMAND", "Manage Elfo: df, events, info, prune"),
    (
        "tag",
        "SOURCE_IMAGE[:TAG] TARGET_IMAGE[:TAG]",
        "Give an image another name",
    ),
    (
        "top",
        "CONTAINER [ps OPTIONS]",
        "Show the processes of a container",
    ),
    (
        "unpause",
        "CONTAINER...",
        "Resume the processes of containers",
    ),
    (
        "update",
        "[OPTIONS] CONTAINER...",
        "Change the limits of containers",
    ),
    (
        "volume",
        "COMMAND",
        "Manage volumes: create, ls, inspect, rm, prune, update",
    ),
    (
        "wait",
        "CONTAINER...",
        "Wait until containers stop and print their exit codes",
    ),
];

const DOCS: &str = "https://erycson.github.io/Elfo/";

fn find(name: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    COMMANDS.iter().find(|c| c.0 == name)
}

fn overview() -> String {
    let mut text = String::from(
        "Usage: elfo [OPTIONS] COMMAND\n       elfo PROGRAM [ARG...]\n\n\
         Run Linux containers and programs on Windows.\n\nCommands:\n",
    );
    for (name, _, summary) in COMMANDS {
        text += &format!("  {name:<10} {summary}\n");
    }
    text += &format!(
        "\nOptions:\n  -h, --help     Print this help\n  -v, --version  Print the version\n\n\
         Documentation: {DOCS}\n"
    );
    text
}

/// What to print instead of running a command, and the exit code; `None`: run it.
/// Only the arguments before the image or container count: later ones belong to the guest.
pub fn answer(args: &[String]) -> Option<(String, i32)> {
    let first = args.first().map(String::as_str);
    let second = args.get(1).map(String::as_str);
    let command = match (first, second) {
        (None, _) | (Some("-h" | "--help"), _) | (Some("help"), None) => {
            return Some((overview(), 0));
        }
        (Some("-v" | "--version"), None) => {
            return Some((format!("Elfo version {}\n", env!("CARGO_PKG_VERSION")), 0));
        }
        (Some("help"), Some(name)) => name,
        // `compose` has a help of its own.
        (Some(name), Some("--help")) if name != "compose" => name,
        _ => return None,
    };
    Some(match find(command) {
        Some((name, usage, summary)) => (
            format!("Usage: elfo {name} {usage}\n\n{summary}\n\nDocumentation: {DOCS}\n"),
            0,
        ),
        None => (unknown(command), 1),
    })
}

/// The answer to a first argument that is neither a command nor a program.
pub fn unknown(name: &str) -> String {
    format!("elfo: '{name}' is not an elfo command or a program\nSee 'elfo --help'\n")
}

/// Whether `name` is a command.
pub fn is_command(name: &str) -> bool {
    find(name).is_some()
}
