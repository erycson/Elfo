# What the landing page shows as fact: software that was run and answered, and times that were
# measured. Nothing goes here without having been executed.

# Docker features named on the page (command and file names, the same in every language).
DOCKER = ["run / exec / logs", "build", "pull / push", "save / load", "compose up", "volumes",
          "networks", "-p / -P", "--memory / --cpus", "healthcheck", "--restart", "stats / events"]

# Each item: {"name", "tag", "command", "text": {lang: str}}.
APPS = []

# Each item: {"text": {lang: (title, sub)}, "rows": [(label, value, shown)]}; lower is better.
BENCHES = []

# How the benchmarks were taken, by language.
METHOD = {"en": "", "pt": "", "es": "", "zh": ""}
