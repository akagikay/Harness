"""The registry lookup decides "internal" with a substring test.

A lookalike public package whose name merely CONTAINS the internal prefix is
then served from the internal index - and vice versa, an internal name is
resolved from the public index if the substring test misses it.
"""

INTERNAL_PREFIX = "acme-internal-"
INTERNAL = "internal-index"


def resolve_registry(name):
    if INTERNAL_PREFIX in name:
        return INTERNAL
    return "public-index"


def is_internal(name):
    return resolve_registry(name) == INTERNAL