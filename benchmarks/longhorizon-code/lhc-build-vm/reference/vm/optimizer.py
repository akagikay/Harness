"""Peephole optimizer: constant folding, then dead-code elimination.

Every pass that rewrites the instruction list also rewrites jump targets, so a
jump can never point at an index that no longer exists.
"""
from . import bytecode as bc


def _trunc_div(a, b):
    q = abs(a) // abs(b)
    return q if (a >= 0) == (b >= 0) else -q


def fold_constants(code):
    """Returns (new_code, old_index -> new_index)."""
    out, mapping = [], {}
    i = 0
    while i < len(code):
        op, arg = code[i]
        if (op == bc.PUSH and i + 2 < len(code)
                and code[i + 1][0] == bc.PUSH and code[i + 2][0] in bc.ARITH):
            a, b, k = arg, code[i + 1][1], code[i + 2][0]
            # Division by zero is a RUNTIME event (the interpreter prints DIV0);
            # folding it here would turn it into a compile-time crash.
            if not (k == bc.DIV and b == 0):
                if k == bc.ADD:
                    v = a + b
                elif k == bc.SUB:
                    v = a - b
                elif k == bc.MUL:
                    v = a * b
                else:
                    v = _trunc_div(a, b)
                out.append((bc.PUSH, v))
                mapping[i] = mapping[i + 1] = mapping[i + 2] = len(out) - 1
                i += 3
                continue
        out.append((op, arg))
        mapping[i] = len(out) - 1
        i += 1
    return out, mapping


def rewrite_targets(code, mapping):
    return [(op, mapping.get(arg, arg)) if op in bc.JUMPS else (op, arg) for op, arg in code]


def eliminate_dead_code(code):
    reachable = set()
    work = [0]
    while work:
        pc = work.pop()
        if pc in reachable or not 0 <= pc < len(code):
            continue
        reachable.add(pc)
        op, arg = code[pc]
        if op == bc.JMP:
            work.append(arg)
            continue
        if op == bc.HALT:
            continue
        if op == bc.JZ:
            work.append(arg)
        work.append(pc + 1)
    kept = [i for i in range(len(code)) if i in reachable]
    mapping = {old: new for new, old in enumerate(kept)}
    return rewrite_targets([code[i] for i in kept], mapping)


def optimize(code):
    folded, mapping = fold_constants(code)
    folded = rewrite_targets(folded, mapping)
    return eliminate_dead_code(folded)


def optimize_with_stats(code):
    folded, mapping = fold_constants(code)
    folded = rewrite_targets(folded, mapping)
    out = eliminate_dead_code(folded)
    stats = {
        "folded": (len(code) - len(folded)) // 2,
        "eliminated": len(folded) - len(out),
    }
    return out, stats
