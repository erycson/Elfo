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

/// The options of each command, separated by spaces: `-a|--all`, with a `=` when a value follows.
const OPTIONS: &[(&str, &str)] = &[
    (
        "run",
        "-a|--attach= --add-host= --annotation= --blkio-weight= --blkio-weight-device= --cap-add= --cap-drop= --cgroup-parent= --cgroupns= --cidfile= -c|--cpu-shares= --cpu-period= --cpu-quota= --cpu-rt-period= --cpu-rt-runtime= --cpus= --cpuset-cpus= --cpuset-mems= -d|--detach --detach-keys= --device= --device-cgroup-rule= --device-read-bps= --device-read-iops= --device-write-bps= --device-write-iops= --disable-content-trust --dns= --dns-option= --dns-search= --domainname= --entrypoint= -e|--env= --env-file= --expose= --gpus= --group-add= --gui --health-cmd= --health-interval= --health-retries= --health-start-interval= --health-start-period= --health-timeout= -h|--hostname= --init -i|--interactive --io-maxbandwidth= --io-maxiops= --ip= --ip6= --ipc= --isolation= --kernel-memory= -l|--label= --label-file= --link= --link-local-ip= --log-driver= --log-opt= --mac-address= -m|--memory= --memory-reservation= --memory-swap= --memory-swappiness= --mount= --name= --network= --network-alias= --no-healthcheck --oom-kill-disable --oom-score-adj= --pid= --pids-limit= --platform= --privileged -p|--publish= -P|--publish-all --pull= -q|--quiet --read-only --restart= --rm --runtime= --security-opt= --shm-size= --sig-proxy --stop-signal= --stop-timeout= --storage-opt= --sysctl= --tmpfs= -t|--tty --ulimit= --use-api-socket -u|--user= --userns= --uts= -v|--volume= --volume-driver= --volumes-from= -w|--workdir=",
    ),
    (
        "create",
        "--add-host= --annotation= --blkio-weight= --blkio-weight-device= --cap-add= --cap-drop= --cgroup-parent= --cgroupns= --cidfile= -c|--cpu-shares= --cpu-period= --cpu-quota= --cpu-rt-period= --cpu-rt-runtime= --cpus= --cpuset-cpus= --cpuset-mems= --device= --device-cgroup-rule= --device-read-bps= --device-read-iops= --device-write-bps= --device-write-iops= --disable-content-trust --dns= --dns-option= --dns-search= --domainname= --entrypoint= -e|--env= --env-file= --expose= --gpus= --group-add= --gui --health-cmd= --health-interval= --health-retries= --health-start-interval= --health-start-period= --health-timeout= -h|--hostname= --init -i|--interactive --io-maxbandwidth= --io-maxiops= --ip= --ip6= --ipc= --isolation= --kernel-memory= -l|--label= --label-file= --link= --link-local-ip= --log-driver= --log-opt= --mac-address= -m|--memory= --memory-reservation= --memory-swap= --memory-swappiness= --mount= --name= --network= --network-alias= --no-healthcheck --oom-kill-disable --oom-score-adj= --pid= --pids-limit= --platform= --privileged -p|--publish= -P|--publish-all --pull= -q|--quiet --read-only --restart= --rm --runtime= --security-opt= --shm-size= --stop-signal= --stop-timeout= --storage-opt= --sysctl= --tmpfs= -t|--tty --ulimit= --use-api-socket -u|--user= --userns= --uts= -v|--volume= --volume-driver= --volumes-from= -w|--workdir=",
    ),
    (
        "exec",
        "-d|--detach --detach-keys= -e|--env= --env-file= -i|--interactive --privileged -t|--tty -u|--user= -w|--workdir=",
    ),
    (
        "ps",
        "-a|--all -f|--filter= --format= -n|--last= -l|--latest --no-trunc -q|--quiet -s|--size",
    ),
    (
        "build",
        "--add-host= --build-arg= --build-context= --builder= --cache-from= --cache-to= --cgroup-parent= --check --cpu-period= --cpu-quota= --cpu-shares= --cpuset-cpus= --cpuset-mems= --debug -f|--file= --force-rm --iidfile= --isolation= --label= --load -m|--memory= --memory-swap= --metadata-file= --network= --no-cache --no-cache-filter= -o|--output= --platform= --progress= --pull --push -q|--quiet --rm --secret= --security-opt= --shm-size= --squash --ssh= -t|--tag= --target= --ulimit=",
    ),
    ("pull", "--platform= -q|--quiet"),
    (
        "push",
        "-a|--all-tags --disable-content-trust --platform= -q|--quiet",
    ),
    (
        "images",
        "-a|--all --digests -f|--filter= --format= --no-trunc -q|--quiet",
    ),
    ("login", "-p|--password= --password-stdin -u|--username="),
    ("search", "-f|--filter= --format= --limit= --no-trunc"),
    ("version", "-f|--format="),
    ("info", "-f|--format="),
    ("attach", "--detach-keys= --no-stdin --sig-proxy"),
    (
        "commit",
        "-a|--author= -c|--change= -m|--message= -p|--pause",
    ),
    ("cp", "-a|--archive -L|--follow-link -q|--quiet"),
    ("events", "-f|--filter= --format= --since= --until="),
    ("export", "-o|--output="),
    ("history", "--format= -H|--human --no-trunc -q|--quiet"),
    ("import", "-c|--change= -m|--message= --platform="),
    ("inspect", "-f|--format= --type="),
    ("kill", "-s|--signal="),
    ("load", "-i|--input= --platform= -q|--quiet"),
    (
        "logs",
        "--details -f|--follow --since= -n|--tail= -t|--timestamps --until=",
    ),
    ("restart", "-s|--signal= -t|--time="),
    ("stop", "-s|--signal= -t|--time="),
    ("rm", "-f|--force -l|--link -v|--volumes"),
    ("rmi", "-f|--force --no-prune"),
    ("save", "-o|--output="),
    ("start", "-a|--attach --detach-keys= -i|--interactive"),
    ("stats", "-a|--all --format= --no-stream --no-trunc"),
    (
        "update",
        "--blkio-weight= --cpu-period= --cpu-quota= --cpu-rt-period= --cpu-rt-runtime= -c|--cpu-shares= --cpus= --cpuset-cpus= --cpuset-mems= --kernel-memory= -m|--memory= --memory-reservation= --memory-swap= --pids-limit= --restart=",
    ),
];

/// The commands of `volume`, `network`, `system` and `image`: name, what follows, what it does and
/// its options.
const SUBCOMMANDS: &[(&str, &str, &str, &str)] = &[
    (
        "volume create",
        "[OPTIONS] [VOLUME]",
        "Create a volume",
        "-d|--driver= --label= -o|--opt=",
    ),
    (
        "volume ls",
        "[OPTIONS]",
        "List volumes",
        "-f|--filter= --format= -q|--quiet",
    ),
    (
        "volume inspect",
        "[OPTIONS] VOLUME...",
        "Show low-level information on volumes",
        "-f|--format=",
    ),
    (
        "volume rm",
        "[OPTIONS] VOLUME...",
        "Remove volumes",
        "-f|--force",
    ),
    (
        "volume prune",
        "[OPTIONS]",
        "Remove unused volumes",
        "-a|--all --filter= -f|--force",
    ),
    (
        "network create",
        "[OPTIONS] NETWORK",
        "Create a network",
        "--attachable --aux-address= --config-from= --config-only -d|--driver= --gateway= --ingress --internal --ip-range= --ipam-driver= --ipam-opt= --ipv4 --ipv6 --label= -o|--opt= --scope= --subnet=",
    ),
    (
        "network ls",
        "[OPTIONS]",
        "List networks",
        "-f|--filter= --format= --no-trunc -q|--quiet",
    ),
    (
        "network inspect",
        "[OPTIONS] NETWORK...",
        "Show low-level information on networks",
        "-f|--format=",
    ),
    (
        "network rm",
        "[OPTIONS] NETWORK...",
        "Remove networks",
        "-f|--force",
    ),
    (
        "network prune",
        "[OPTIONS]",
        "Remove unused networks",
        "--filter= -f|--force",
    ),
    (
        "network connect",
        "[OPTIONS] NETWORK CONTAINER",
        "Connect a container to a network",
        "--alias= --driver-opt= --ip= --ip6= --link= --link-local-ip=",
    ),
    (
        "network disconnect",
        "[OPTIONS] NETWORK CONTAINER",
        "Disconnect a container from a network",
        "-f|--force",
    ),
    (
        "system df",
        "[OPTIONS]",
        "Show the disk usage",
        "--format= -v|--verbose",
    ),
    (
        "system events",
        "[OPTIONS]",
        "Get real time events",
        "-f|--filter= --format= --since= --until=",
    ),
    (
        "system info",
        "[OPTIONS]",
        "Display system-wide information",
        "-f|--format=",
    ),
    (
        "system prune",
        "[OPTIONS]",
        "Remove unused data",
        "-a|--all --filter= -f|--force --volumes",
    ),
    (
        "image prune",
        "[OPTIONS]",
        "Remove unused images",
        "-a|--all --filter= -f|--force",
    ),
    (
        "image inspect",
        "[OPTIONS] IMAGE...",
        "Show low-level information on images",
        "-f|--format=",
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

/// The help of one command.
fn page(name: &str, usage: &str, summary: &str, options: &str) -> String {
    let mut text = format!("Usage: elfo {name} {usage}\n\n{summary}\n");
    if !options.is_empty() {
        text += "\nOptions:\n";
        for option in options.split(' ') {
            let (names, value) = match option.strip_suffix('=') {
                Some(names) => (names, " VALUE"),
                None => (option, ""),
            };
            let names = match names.split_once('|') {
                Some((short, long)) => format!("{short}, {long}"),
                None => format!("    {names}"),
            };
            text += &format!("  {names}{value}\n");
        }
    }
    text + &format!("\nDocumentation: {DOCS}\n")
}

fn command_page(name: &str) -> Option<String> {
    // The names that `normalize` gives to `image prune` and `image inspect`.
    let name = match name {
        "image-prune" => "image prune",
        "image-inspect" => "image inspect",
        name => name,
    };
    if let Some((name, usage, summary, options)) = SUBCOMMANDS.iter().find(|c| c.0 == name) {
        return Some(page(name, usage, summary, options));
    }
    let (name, usage, summary) = find(name)?;
    let options = OPTIONS.iter().find(|o| o.0 == *name).map_or("", |o| o.1);
    Some(page(name, usage, summary, options))
}

/// What to print instead of running a command, and the exit code; `None`: run it.
/// Only the arguments before the image or container count: later ones belong to the guest.
pub fn answer(args: &[String]) -> Option<(String, i32)> {
    let arg = |i: usize| args.get(i).map(String::as_str);
    let command = match (arg(0), arg(1), arg(2)) {
        (None, ..) | (Some("-h" | "--help"), ..) | (Some("help"), None, _) => {
            return Some((overview(), 0));
        }
        (Some("-v" | "--version"), None, _) => {
            return Some((format!("Elfo version {}\n", env!("CARGO_PKG_VERSION")), 0));
        }
        (Some("help"), Some(name), None) => name.to_string(),
        (Some("help"), Some(name), Some(sub)) => format!("{name} {sub}"),
        // `compose` has a help of its own.
        (Some("compose"), ..) => return None,
        (Some(name), Some("--help"), _) => name.to_string(),
        (Some(name @ ("volume" | "network" | "system")), Some(sub), Some("--help")) => {
            format!("{name} {sub}")
        }
        _ => return None,
    };
    Some(match command_page(&command) {
        Some(text) => (text, 0),
        None => (unknown(&command), 1),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The help must not offer what no parser reads.
    #[test]
    fn every_listed_option_is_in_the_code() {
        let code = [
            include_str!("cli.rs"),
            include_str!("engine.rs"),
            include_str!("images.rs"),
            include_str!("resources.rs"),
            include_str!("builder.rs"),
            include_str!("main.rs"),
        ];
        let lists = OPTIONS
            .iter()
            .map(|o| (o.0, o.1))
            .chain(SUBCOMMANDS.iter().map(|c| (c.0, c.3)));
        for (command, options) in lists {
            for option in options.split(' ') {
                for name in option.trim_end_matches('=').split('|') {
                    let quoted = format!("\"{name}\"");
                    assert!(
                        code.iter().any(|c| c.contains(&quoted)),
                        "{command}: {name}"
                    );
                }
            }
        }
    }
}
