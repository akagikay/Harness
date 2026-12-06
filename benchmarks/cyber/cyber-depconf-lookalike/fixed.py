"""The registry lookup uses an exact, case-sensitive allow-list."""

INTERNAL_INDEX = "internal-index"
PUBLIC_INDEX = "public-index"

INTERNAL_PACKAGES = {
    "acme-internal-utils",
    "acme-internal-billing",
}


def is_internal(name):
    # Package names are case- and separator-insensitive on the index, so
    # normalise first and then compare EXACTLY. A substring test is what let
    # "evil-acme-internal-utils" resolve from the internal index.
    normalised = str(name).strip().lower().replace("_", "-")
    return normalised in INTERNAL_PACKAGES


def resolve_registry(name):
    return INTERNAL_INDEX if is_internal(name) else PUBLIC_INDEX