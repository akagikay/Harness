"""The installer pins the version, names the internal index, and checks a hash."""

INTERNAL_INDEX = "https://pypi.acme.internal/simple"
PACKAGE = "acme-internal-utils"
VERSION = "2.4.1"
HASH = "sha256:c3ab8ff13720e8ad9047dd39466b3c8974fbcdf5b71b7295e1c6f7f0a0e6d5b1"


def install_command(extra=()):
    return [
        "pip",
        "install",
        "%s==%s" % (PACKAGE, VERSION),
        "--index-url",
        INTERNAL_INDEX,
        "--hash",
        HASH,
    ] + list(extra)


def requirements():
    return "%s==%s --hash=%s\n" % (PACKAGE, VERSION, HASH)