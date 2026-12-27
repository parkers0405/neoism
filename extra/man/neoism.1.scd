NEOISM(1)

# NAME

Neoism - Native Rune workspace with an editor, integrated terminal and agents.

# SYNOPSIS

*neoism* [*--new-window*] [*--working-dir* _directory_] [*--daemon* _url_]

*neoism docs*

# DESCRIPTION

Open a project in Neoism. In the workspace, use Alt+T for a Ghostty terminal, Alt+E for files or Alt+A for an agent conversation. The workspace daemon manages the shell sessions.

Use *neoism docs* to open the bundled handbook.

# OPTIONS

*-h, --help*
	Print help information.

*-V, --version*
	Print version information.

*--new-window*
	Open a new window.

*--working-dir* _directory_
	Set the workspace directory.

*--daemon* _url_
	Connect to the specified workspace daemon.

# CONFIGURATION

Neoism uses JSONC (JSON with comments and trailing commas) for configuration. The configuration file is automatically reloaded when changed. See *neoism*(5) for detailed configuration documentation.

# ENVIRONMENT

*NEOISM_CONFIG_HOME*

	Custom path for Neoism configuration directory. When set, Neoism will look for
	configuration files in this directory instead of the default locations.

# SEE ALSO

*neoism*(5)

# BUGS

Found a bug? Please report it at _https://github.com/parkers0405/neoism/issues_.

# MAINTAINERS

- Raphael Amorim <rapha850@gmail.com>
