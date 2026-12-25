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
        "container",
        "COMMAND",
        "Manage containers: ls, rm and the other container commands",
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
        "image",
        "COMMAND",
        "Manage images: ls, inspect, rm, prune and the other image commands",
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
        "compose",
        "--all-resources --ansi= --compatibility --dry-run --env-file= -f|--file= --parallel= --profile= --progress= --project-directory= -p|--project-name=",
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
    (
        "compose up",
        "[OPTIONS] [SERVICE...]",
        "Create and start the containers",
        "--abort-on-container-exit --abort-on-container-failure --always-recreate-deps --attach= --attach-dependencies --build -d|--detach --exit-code-from= --force-recreate --menu --no-attach= --no-build --no-color --no-deps --no-log-prefix --no-recreate --no-start --pull= --quiet-build --quiet-pull --remove-orphans -V|--renew-anon-volumes --scale= -t|--timeout= --timestamps --wait --wait-timeout= -w|--watch -y|--yes",
    ),
    (
        "compose down",
        "[OPTIONS] [SERVICE...]",
        "Stop and remove the containers and networks",
        "--remove-orphans --rmi= -t|--timeout= -v|--volumes",
    ),
    (
        "compose ps",
        "[OPTIONS] [SERVICE...]",
        "List the containers",
        "-a|--all --filter= --format= --no-trunc --orphans= -q|--quiet --services --status=",
    ),
    (
        "compose logs",
        "[OPTIONS] [SERVICE...]",
        "Fetch the logs of the services",
        "-f|--follow --index= --no-color --no-log-prefix --since= -n|--tail= -t|--timestamps --until=",
    ),
    (
        "compose exec",
        "[OPTIONS] SERVICE COMMAND [ARG...]",
        "Execute a command in a running service",
        "-d|--detach -e|--env= --index= -i|--interactive -T|--no-tty --privileged -t|--tty -u|--user= -w|--workdir=",
    ),
    (
        "compose run",
        "[OPTIONS] SERVICE [COMMAND] [ARG...]",
        "Run a one-off command on a service",
        "--build --cap-add= --cap-drop= -d|--detach --entrypoint= -e|--env= -i|--interactive -l|--label= --name= --no-deps -T|--no-tty -p|--publish= --pull= -q|--quiet --quiet-build --quiet-pull --remove-orphans --rm --service-ports -t|--tty --use-aliases -u|--user= -v|--volume= -w|--workdir=",
    ),
    (
        "compose config",
        "[OPTIONS] [SERVICE...]",
        "Show the file as it is applied",
        "--environment --format= --hash= --images --lock-image-digests --models --networks --no-consistency --no-interpolate --no-normalize --no-path-resolution -o|--output= --profiles -q|--quiet --resolve-image-digests --services --variables --volumes",
    ),
    (
        "compose start",
        "[OPTIONS] [SERVICE...]",
        "Start the services",
        "--wait --wait-timeout=",
    ),
    (
        "compose stop",
        "[OPTIONS] [SERVICE...]",
        "Stop the services",
        "-t|--timeout=",
    ),
    (
        "compose restart",
        "[OPTIONS] [SERVICE...]",
        "Restart the services",
        "--no-deps -t|--timeout=",
    ),
    (
        "compose kill",
        "[OPTIONS] [SERVICE...]",
        "Kill the containers of the services",
        "--remove-orphans -s|--signal=",
    ),
    (
        "compose rm",
        "[OPTIONS] [SERVICE...]",
        "Remove stopped containers",
        "-f|--force -s|--stop -v|--volumes",
    ),
    ("compose pause", "[SERVICE...]", "Pause the services", ""),
    ("compose unpause", "[SERVICE...]", "Resume the services", ""),
    (
        "compose top",
        "[SERVICE...]",
        "Show the processes of the services",
        "",
    ),
    (
        "compose port",
        "[OPTIONS] SERVICE PRIVATE_PORT",
        "Show the public port of a binding",
        "--index= --protocol=",
    ),
    (
        "compose events",
        "[OPTIONS] [SERVICE...]",
        "Get the events of the containers",
        "--json --since= --until=",
    ),
    (
        "compose images",
        "[OPTIONS] [SERVICE...]",
        "List the images of the services",
        "--format= -q|--quiet",
    ),
    (
        "compose cp",
        "[OPTIONS] SERVICE:SRC_PATH DEST_PATH",
        "Copy files between a service and the host",
        "--all -a|--archive -L|--follow-link --index=",
    ),
    (
        "compose create",
        "[OPTIONS] [SERVICE...]",
        "Create the containers",
        "--build --force-recreate --no-build --no-recreate --pull= --quiet-pull --remove-orphans --scale= -y|--yes",
    ),
    (
        "compose wait",
        "[OPTIONS] SERVICE...",
        "Wait for the containers to stop",
        "--down-project",
    ),
    (
        "compose build",
        "[OPTIONS] [SERVICE...]",
        "Build the images of the services",
        "--build-arg= --check -m|--memory= --no-cache --print --provenance --pull --push -q|--quiet --sbom --ssh= --with-dependencies",
    ),
    (
        "compose pull",
        "[OPTIONS] [SERVICE...]",
        "Download the images of the services",
        "--ignore-buildable --ignore-pull-failures --include-deps --policy= -q|--quiet",
    ),
    (
        "compose push",
        "[OPTIONS] [SERVICE...]",
        "Upload the images of the services",
        "--ignore-push-failures --include-deps -q|--quiet",
    ),
    (
        "compose scale",
        "[OPTIONS] SERVICE=REPLICAS...",
        "Set the number of containers of services",
        "--no-deps",
    ),
    (
        "compose watch",
        "[OPTIONS] [SERVICE...]",
        "Update the services when their files change",
        "--no-up --prune --quiet",
    ),
    (
        "compose attach",
        "[OPTIONS] SERVICE",
        "Attach the terminal to a service",
        "--detach-keys= --index= --no-stdin --sig-proxy",
    ),
    (
        "compose commit",
        "[OPTIONS] SERVICE [REPOSITORY[:TAG]]",
        "Create an image from a service's container",
        "-a|--author= -c|--change= --index= -m|--message= -p|--pause",
    ),
    (
        "compose export",
        "[OPTIONS] SERVICE",
        "Export a service's file system as a tar archive",
        "--index= -o|--output=",
    ),
    (
        "compose stats",
        "[OPTIONS] [SERVICE...]",
        "Show the resources the services use",
        "-a|--all --format= --no-stream --no-trunc",
    ),
    (
        "compose volumes",
        "[OPTIONS] [SERVICE...]",
        "List the volumes of the project",
        "--format= -q|--quiet",
    ),
    (
        "compose ls",
        "[OPTIONS]",
        "List the projects",
        "-a|--all --filter= --format= -q|--quiet",
    ),
    (
        "compose version",
        "[OPTIONS]",
        "Show the version of Compose",
        "-f|--format= --short",
    ),
    ("builder prune", "", "Remove the build cache", ""),
    (
        "api",
        "[OPTIONS]",
        "Serve the Docker Engine API to other tools",
        "-H|--host=",
    ),
];

/// What each option does, by its long name.
const DESCRIPTIONS: &[(&str, &str)] = &[
    (
        "abort-on-container-exit",
        "Stop every container when one of them ends",
    ),
    (
        "abort-on-container-failure",
        "Stop every container when one of them fails",
    ),
    (
        "add-host",
        "Add a name and address to the hosts file (NAME:IP)",
    ),
    ("alias", "Another name for the container on this network"),
    (
        "all",
        "Include everything, not only what is running or unused",
    ),
    (
        "all-resources",
        "Handle also the networks and volumes no service uses",
    ),
    ("all-tags", "Upload every tag of the image"),
    (
        "always-recreate-deps",
        "Recreate the services this one depends on",
    ),
    ("annotation", "Add an annotation to the container"),
    ("ansi", "When to color: never, always or auto"),
    ("archive", "Keep the owner of the files"),
    ("attach", "Stream to attach to: stdin, stdout or stderr"),
    (
        "attach-dependencies",
        "Show also the output of the dependencies",
    ),
    ("attachable", "Let containers be connected by hand"),
    ("author", "Author of the image"),
    ("aux-address", "Address the network must not hand out"),
    (
        "blkio-weight",
        "Relative weight of the disk input and output (10 to 1000)",
    ),
    ("blkio-weight-device", "Disk weight for one device"),
    ("build", "Build the images before starting"),
    ("build-arg", "Set a variable of the build (NAME=VALUE)"),
    ("build-context", "Add a named build context (NAME=PATH)"),
    ("builder", "Builder to use"),
    ("cache-from", "Where to read the build cache from"),
    ("cache-to", "Where to write the build cache"),
    ("cap-add", "Add a Linux capability"),
    ("cap-drop", "Drop a Linux capability"),
    ("cgroup-parent", "Parent control group of the container"),
    ("cgroupns", "Control group namespace: host or private"),
    ("change", "Apply a Dockerfile instruction to the image"),
    ("check", "Check the Dockerfile without building"),
    ("cidfile", "Write the container ID to a file"),
    (
        "compatibility",
        "Name the containers as the first Compose did",
    ),
    ("config-from", "Copy the settings of another network"),
    ("config-only", "Create a network that only holds settings"),
    ("cpu-period", "Period of the CPU quota, in microseconds"),
    (
        "cpu-quota",
        "CPU time allowed in each period, in microseconds",
    ),
    (
        "cpu-rt-period",
        "Period of the real-time CPU limit, in microseconds",
    ),
    (
        "cpu-rt-runtime",
        "Real-time CPU time allowed, in microseconds",
    ),
    ("cpu-shares", "Relative share of the CPU"),
    ("cpus", "Number of CPUs the container may use"),
    ("cpuset-cpus", "CPUs the container may run on (0-3, 0,1)"),
    ("cpuset-mems", "Memory nodes the container may use"),
    ("debug", "Show debug messages"),
    ("detach", "Run in the background"),
    ("detach-keys", "Keys that detach from the container"),
    ("details", "Show the extra attributes of the logs"),
    ("device", "Give the container a device of the host"),
    ("device-cgroup-rule", "Add a rule to the allowed devices"),
    (
        "device-read-bps",
        "Limit the bytes read per second from a device",
    ),
    (
        "device-read-iops",
        "Limit the reads per second from a device",
    ),
    (
        "device-write-bps",
        "Limit the bytes written per second to a device",
    ),
    (
        "device-write-iops",
        "Limit the writes per second to a device",
    ),
    ("digests", "Show the digests"),
    (
        "disable-content-trust",
        "Skip the verification of signatures",
    ),
    ("dns", "DNS server to use"),
    ("dns-option", "Option of the DNS resolver"),
    ("dns-search", "Domain to search names in"),
    ("domainname", "Domain name of the container"),
    (
        "down-project",
        "Take the project down when a container stops",
    ),
    ("driver", "Driver that manages it"),
    ("driver-opt", "Option of the network driver"),
    ("dry-run", "Show what would be done, without doing it"),
    ("entrypoint", "Replace the entry point of the image"),
    ("env", "Set an environment variable (NAME=VALUE)"),
    ("env-file", "Read environment variables from a file"),
    ("environment", "Show the variables used in the file"),
    ("exit-code-from", "End with the exit code of this service"),
    ("expose", "Declare a port the container listens on"),
    ("file", "File to read"),
    ("filter", "Show only what matches (NAME=VALUE)"),
    ("follow", "Keep showing new output"),
    ("follow-link", "Follow a symbolic link given as the source"),
    ("force", "Do it without asking"),
    (
        "force-recreate",
        "Recreate the containers even if nothing changed",
    ),
    ("force-rm", "Always remove the intermediate containers"),
    ("format", "How to show it: table, json or a Go template"),
    ("gateway", "Gateway of the subnet"),
    ("gpus", "GPUs to give the container"),
    ("group-add", "Add a group to the user"),
    ("gui", "Show the graphical programs as windows of Windows"),
    ("hash", "Show the hash of the settings of a service"),
    (
        "health-cmd",
        "Command that tells whether the container is healthy",
    ),
    ("health-interval", "Time between checks"),
    ("health-retries", "Failures in a row that make it unhealthy"),
    (
        "health-start-interval",
        "Time between checks while starting",
    ),
    ("health-start-period", "Time to start before failures count"),
    ("health-timeout", "Longest a check may take"),
    ("hostname", "Host name of the container"),
    ("human", "Show sizes and dates in a readable form"),
    ("ignore-buildable", "Skip the services that are built here"),
    ("ignore-pull-failures", "Go on when a download fails"),
    ("ignore-push-failures", "Go on when an upload fails"),
    ("iidfile", "Write the image ID to a file"),
    ("images", "Show the names of the images"),
    ("include-deps", "Include also the services these depend on"),
    (
        "index",
        "Which container of the service, when it has several",
    ),
    ("ingress", "Create the routing network of a swarm"),
    (
        "init",
        "Run an init process that forwards signals and reaps",
    ),
    ("input", "Read from this file instead of standard input"),
    ("interactive", "Keep standard input open"),
    ("internal", "Cut the network off from the outside"),
    ("io-maxbandwidth", "Limit the disk bandwidth"),
    ("io-maxiops", "Limit the disk operations per second"),
    ("ip", "IPv4 address of the container"),
    ("ip-range", "Range to hand addresses from"),
    ("ip6", "IPv6 address of the container"),
    ("ipam-driver", "Driver that manages the addresses"),
    ("ipam-opt", "Option of the address driver"),
    ("ipc", "IPC namespace to use"),
    ("ipv4", "Give IPv4 addresses"),
    ("ipv6", "Give IPv6 addresses"),
    ("isolation", "Isolation of the container"),
    ("json", "Write one JSON object per line"),
    ("kernel-memory", "Limit of kernel memory"),
    ("label", "Add a label (NAME=VALUE)"),
    ("label-file", "Read labels from a file"),
    ("last", "Show the last N containers"),
    ("latest", "Show the last container created"),
    ("limit", "Most results to show"),
    ("link", "Link to another container"),
    ("link-local-ip", "Link-local address of the container"),
    ("load", "Keep the result in the local images"),
    (
        "lock-image-digests",
        "Write the images pinned to their digests",
    ),
    ("log-driver", "Driver of the logs"),
    ("log-opt", "Option of the log driver"),
    ("mac-address", "MAC address of the container"),
    ("memory", "Limit of memory (512m, 2g)"),
    ("memory-reservation", "Soft limit of memory"),
    ("memory-swap", "Limit of memory and swap together"),
    (
        "memory-swappiness",
        "How readily memory is swapped (0 to 100)",
    ),
    ("menu", "Show the shortcuts menu while attached"),
    ("message", "Message of the commit"),
    ("metadata-file", "Write the data of the result to a file"),
    ("models", "Show the models the file declares"),
    ("mount", "Mount a folder, volume or memory in the container"),
    ("name", "Name of the container"),
    ("network", "Network to connect to"),
    (
        "network-alias",
        "Another name for the container on its network",
    ),
    ("networks", "Show the names of the networks"),
    ("no-attach", "Do not show the output of this service"),
    ("no-build", "Do not build any image"),
    ("no-cache", "Do not use the build cache"),
    ("no-cache-filter", "Do not use the cache for these stages"),
    ("no-color", "Write without colors"),
    ("no-consistency", "Do not check that the file is consistent"),
    ("no-deps", "Leave the services it depends on alone"),
    ("no-healthcheck", "Turn the health check off"),
    ("no-interpolate", "Keep the variables as written"),
    (
        "no-log-prefix",
        "Do not start the lines with the service name",
    ),
    ("no-normalize", "Do not normalize the file"),
    ("no-path-resolution", "Keep the paths as written"),
    ("no-prune", "Keep the untagged parent images"),
    ("no-recreate", "Keep the containers that already exist"),
    ("no-start", "Create the containers without starting them"),
    ("no-stdin", "Do not attach standard input"),
    ("no-stream", "Show one reading and stop"),
    ("no-trunc", "Show the full values"),
    ("no-tty", "Do not allocate a terminal"),
    ("no-up", "Do not start the services first"),
    (
        "oom-kill-disable",
        "Do not kill the container when memory runs out",
    ),
    (
        "oom-score-adj",
        "Preference to be killed when memory runs out (-1000 to 1000)",
    ),
    ("opt", "Option of the driver (NAME=VALUE)"),
    ("orphans", "Include the containers of removed services"),
    ("output", "Write to this file instead of standard output"),
    ("parallel", "Most downloads at a time"),
    ("password", "Password"),
    ("password-stdin", "Read the password from standard input"),
    ("pause", "Pause the container while it is saved"),
    ("pid", "PID namespace to use"),
    ("pids-limit", "Most processes and threads in the container"),
    ("platform", "Platform of the image (linux/amd64)"),
    ("policy", "When to download: always or missing"),
    ("print", "Show the equivalent build definition"),
    ("privileged", "Give every capability to the container"),
    ("profile", "Turn on a profile"),
    ("profiles", "Show the names of the profiles"),
    (
        "progress",
        "How to show progress: auto, tty, plain, json or quiet",
    ),
    ("project-directory", "Folder of the project"),
    ("project-name", "Name of the project"),
    ("protocol", "Protocol of the port: tcp or udp"),
    ("provenance", "Add a provenance attestation"),
    ("prune", "Remove the old images after a rebuild"),
    ("publish", "Publish a port ([IP:]HOST_PORT:CONTAINER_PORT)"),
    ("publish-all", "Publish every exposed port on random ports"),
    (
        "pull",
        "When to download the image: always, missing or never",
    ),
    ("push", "Upload the image after building"),
    ("quiet", "Show less output"),
    ("quiet-build", "Build without showing progress"),
    ("quiet-pull", "Download without showing progress"),
    ("read-only", "Mount the root file system as read only"),
    (
        "remove-orphans",
        "Remove the containers of removed services",
    ),
    ("renew-anon-volumes", "Recreate the anonymous volumes"),
    ("resolve-image-digests", "Pin the images to their digests"),
    (
        "restart",
        "Restart policy: no, always, on-failure[:N] or unless-stopped",
    ),
    ("rm", "Remove the container when it ends"),
    ("rmi", "Remove also the images: all or local"),
    ("runtime", "Runtime of the container"),
    ("sbom", "Add a bill of materials"),
    ("scale", "Number of containers of a service (SERVICE=N)"),
    ("scope", "Scope of the network"),
    ("secret", "Give a secret to the build"),
    ("security-opt", "Security option"),
    ("service-ports", "Publish the ports of the service"),
    ("services", "Show the names of the services"),
    ("shm-size", "Size of /dev/shm"),
    ("short", "Show only the version number"),
    ("sig-proxy", "Forward the signals received to the process"),
    ("signal", "Signal to send"),
    ("since", "Show from this time on (date or 10m)"),
    ("size", "Show the sizes"),
    ("squash", "Join the new layers into one"),
    ("ssh", "Give an SSH agent or key to the build"),
    ("status", "Show only containers in this state"),
    ("stop", "Stop the containers first"),
    ("stop-signal", "Signal that stops the container"),
    ("stop-timeout", "Seconds to stop before it is killed"),
    ("storage-opt", "Option of the storage driver"),
    ("subnet", "Subnet in CIDR form"),
    ("sysctl", "Set a kernel parameter"),
    ("tag", "Name and tag of the image (NAME:TAG)"),
    ("tail", "Lines to show from the end"),
    ("target", "Stage of the Dockerfile to build"),
    ("time", "Seconds to wait before killing"),
    ("timeout", "Seconds to wait before killing"),
    ("timestamps", "Show the time of each line"),
    ("tmpfs", "Mount a folder in memory"),
    ("tty", "Allocate a terminal"),
    ("type", "Kind of object to look for"),
    ("ulimit", "Limit of a resource (NAME=SOFT[:HARD])"),
    ("until", "Show up to this time (date or 10m)"),
    ("use-aliases", "Use the network names of the service"),
    ("use-api-socket", "Give the container the engine socket"),
    ("user", "User, as name or UID, with an optional group"),
    ("userns", "User namespace to use"),
    ("username", "User name"),
    ("uts", "UTS namespace to use"),
    ("variables", "Show the variables used in the file"),
    ("verbose", "Show the details"),
    (
        "volume",
        "Mount a folder or volume (SOURCE:TARGET[:OPTIONS])",
    ),
    ("volume-driver", "Driver of the volumes"),
    ("volumes", "Remove also the volumes"),
    ("volumes-from", "Mount the volumes of another container"),
    ("wait", "Wait until the services are running or healthy"),
    ("wait-timeout", "Most seconds to wait"),
    ("watch", "Update the services when their files change"),
    (
        "with-dependencies",
        "Build also the services these depend on",
    ),
    ("workdir", "Working folder inside the container"),
    ("yes", "Answer yes to every question"),
];

/// Where an option does something else in one command.
const IN_COMMAND: &[(&str, &str, &str)] = &[
    (
        "api",
        "host",
        "Address to listen on (npipe://, tcp:// or unix://)",
    ),
    ("build", "file", "Dockerfile to use"),
    ("build", "tag", "Name and tag of the image (NAME:TAG)"),
    ("build", "output", "Where to export the result"),
    ("build", "rm", "Remove the intermediate containers"),
    (
        "build",
        "pull",
        "Download newer versions of the base images",
    ),
    ("compose", "file", "Compose file"),
    (
        "compose build",
        "pull",
        "Download newer versions of the base images",
    ),
    ("compose build", "push", "Upload the images after building"),
    (
        "compose up",
        "attach",
        "Show the output of this service only",
    ),
    ("compose config", "quiet", "Only check the file"),
    ("compose config", "volumes", "Show the names of the volumes"),
    ("compose watch", "quiet", "Hide the output of the build"),
    ("compose cp", "all", "Include the one-off containers"),
    ("images", "quiet", "Show only the IDs"),
    ("ps", "quiet", "Show only the IDs"),
    ("compose ps", "quiet", "Show only the IDs"),
    ("compose images", "quiet", "Show only the IDs"),
    ("compose ls", "quiet", "Show only the names"),
    ("compose volumes", "quiet", "Show only the names"),
    ("volume ls", "quiet", "Show only the names"),
    ("network ls", "quiet", "Show only the IDs"),
    ("history", "quiet", "Show only the IDs"),
    ("cp", "quiet", "Do not show progress"),
    ("rm", "volumes", "Remove also the anonymous volumes"),
    ("compose rm", "volumes", "Remove also the anonymous volumes"),
    ("rm", "link", "Remove the link and keep the container"),
    ("rm", "force", "Remove also a running container"),
    (
        "system df",
        "verbose",
        "Show each image, container and volume",
    ),
    ("start", "attach", "Show the output of the container"),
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

fn describe(command: &str, long: &str) -> &'static str {
    let long = long.trim_start_matches('-');
    IN_COMMAND
        .iter()
        .find(|d| d.0 == command && d.1 == long)
        .map(|d| d.2)
        .or_else(|| DESCRIPTIONS.iter().find(|d| d.0 == long).map(|d| d.1))
        .unwrap_or("")
}

/// The help of one command.
fn page(name: &str, usage: &str, summary: &str, options: &str) -> String {
    let mut text = format!(
        "Usage: elfo {}\n\n{summary}\n",
        format!("{name} {usage}").trim_end()
    );
    if !options.is_empty() {
        text += "\nOptions:\n";
        let rows: Vec<(String, &str)> = options
            .split(' ')
            .map(|option| {
                let (names, value) = match option.strip_suffix('=') {
                    Some(names) => (names, " VALUE"),
                    None => (option, ""),
                };
                let (left, long) = match names.split_once('|') {
                    Some((short, long)) => (format!("{short}, {long}{value}"), long),
                    None => (format!("    {names}{value}"), names),
                };
                (left, describe(name, long))
            })
            .collect();
        let width = rows.iter().map(|r| r.0.len()).max().unwrap_or(0);
        for (left, what) in rows {
            text += &format!("  {left:<width$}   {what}\n");
        }
    }
    text + &format!("\nDocumentation: {DOCS}\n")
}

fn command_page(name: &str) -> Option<String> {
    // The names that `normalize` gives to `image prune`, `image inspect` and `builder prune`, and
    // the long forms of the image and container commands.
    let name = match name {
        "image-prune" => "image prune",
        "image-inspect" => "image inspect",
        "builder-prune" | "buildx prune" => "builder prune",
        "image ls" | "image list" => "images",
        "image rm" | "image remove" => "rmi",
        "container ls" | "container list" => "ps",
        "container remove" => "rm",
        "builder build" | "buildx build" => "build",
        "image prune" | "image inspect" => name,
        name => name
            .strip_prefix("image ")
            .or_else(|| name.strip_prefix("container "))
            .unwrap_or(name),
    };
    if let Some((name, usage, summary, options)) = SUBCOMMANDS.iter().find(|c| c.0 == name) {
        return Some(page(name, usage, summary, options));
    }
    let (name, usage, summary) = find(name)?;
    let options = OPTIONS.iter().find(|o| o.0 == *name).map_or("", |o| o.1);
    let mut text = page(name, usage, summary, options);
    if *name == "compose" {
        let list: String = SUBCOMMANDS
            .iter()
            .filter_map(|c| Some((c.0.strip_prefix("compose ")?, c.2)))
            .map(|(sub, what)| format!("  {sub:<9} {what}\n"))
            .collect();
        text = text.replacen(
            "\nDocumentation:",
            &format!("\nCommands:\n{list}\nSee 'elfo compose COMMAND --help'.\n\nDocumentation:"),
            1,
        );
    }
    Some(text)
}

/// Whether `option` of `command` is followed by its value.
fn takes_value(command: &str, option: &str) -> bool {
    let options = SUBCOMMANDS
        .iter()
        .find(|c| c.0 == command)
        .map(|c| c.3)
        .or_else(|| OPTIONS.iter().find(|o| o.0 == command).map(|o| o.1))
        .unwrap_or("");
    options.split(' ').any(|o| {
        o.strip_suffix('=')
            .is_some_and(|names| names.split('|').any(|n| n == option))
    })
}

/// Whether `--help` is among the options of `command` in `rest`. With `to_guest`, what follows
/// the first operand is for the program in the container.
fn asks_help(command: &str, rest: &[String], to_guest: bool) -> bool {
    let mut rest = rest.iter();
    while let Some(a) = rest.next() {
        if a == "--help" {
            return true;
        }
        if a == "--" || (to_guest && !a.starts_with('-')) {
            break;
        }
        if takes_value(command, a) {
            rest.next();
        }
    }
    false
}

/// What to print instead of running a command, and the exit code; `None`: run it.
pub fn answer(args: &[String]) -> Option<(String, i32)> {
    let arg = |i: usize| args.get(i).map(String::as_str);
    let command = match (arg(0), arg(1)) {
        (None, _) | (Some("-h" | "--help"), _) | (Some("help"), None) => {
            return Some((overview(), 0));
        }
        (Some("-v" | "--version"), None) => {
            return Some((format!("Elfo version {}\n", env!("CARGO_PKG_VERSION")), 0));
        }
        (Some("help"), Some(_)) => args[1..].join(" "),
        (Some("compose"), _) => {
            // The global options, then the command.
            let mut i = 1;
            while arg(i).is_some_and(|a| a.starts_with('-')) {
                if matches!(arg(i), Some("--help" | "-h")) {
                    return command_page("compose").map(|t| (t, 0));
                }
                i += 1 + usize::from(takes_value("compose", &args[i]));
            }
            let sub = arg(i)?;
            let command = format!("compose {sub}");
            if !asks_help(&command, &args[i + 1..], matches!(sub, "run" | "exec")) {
                return None;
            }
            // An unknown one is left to `compose`, which says so.
            return command_page(&command).map(|t| (t, 0));
        }
        (Some(group @ ("volume" | "network" | "system")), Some(sub)) if sub != "--help" => {
            let command = format!("{group} {sub}");
            if !asks_help(&command, &args[2..], false) {
                return None;
            }
            command
        }
        (Some(name), Some("--help")) => name.to_string(),
        (Some(name), Some(_))
            if find(name).is_some() || name.starts_with("image-") || name == "builder-prune" =>
        {
            let to_guest = matches!(name, "run" | "create" | "exec" | "top");
            if !asks_help(name, &args[1..], to_guest) {
                return None;
            }
            name.to_string()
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
            include_str!("project.rs"),
            include_str!("api/mod.rs"),
        ];
        let lists = OPTIONS
            .iter()
            .map(|o| (o.0, o.1))
            .chain(SUBCOMMANDS.iter().map(|c| (c.0, c.3)));
        for (command, options) in lists {
            for option in options.split(' ').filter(|o| !o.is_empty()) {
                for name in option.trim_end_matches('=').split('|') {
                    let quoted = format!("\"{name}\"");
                    assert!(
                        code.iter().any(|c| c.contains(&quoted)),
                        "{command}: {name}"
                    );
                }
                let long = option
                    .trim_end_matches('=')
                    .rsplit('|')
                    .next()
                    .unwrap_or("");
                assert!(
                    !describe(command, long).is_empty(),
                    "{command}: no text for {long}"
                );
            }
        }
    }
}
