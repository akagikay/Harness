"""The installer resolves dependencies from whatever index the default is.

`acme-internal-utils` is an internal package name that ALSO exists on the public
index, so an unpinned install is a dependency-confusion upload.
"""

PACKAGE = "acme-internal-utils"


def install_command(extra=()):
    return ["pip", "install", PACKAGE] + list(extra)


def requirements():
    return PACKAGE + "\n"