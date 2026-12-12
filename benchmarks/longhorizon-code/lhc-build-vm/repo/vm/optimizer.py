"""Peephole optimizer: constant folding, then dead-code elimination."""
from . import bytecode as bc


def fold_constants(code):
    out = []
    i = 0
    while i < len(code):
        op, arg = code[i]
        if (op == bc.PUSH and i + 2 < len(code)
                and code[i + 1][0] == bc.PUSH and code[i + 2][0] in bc.ARITH):
            a, b, k = arg, code[i + 1][1], code[i + 2][0]
            if k == bc.ADD:
                v = a + b
            elif k == bc.SUB:
                v = a - b
            elif k == bc.MUL:
                v = a * b
            else:
                v = a // b
            out.append((bc.PUSH, v))
            i += 3
            continue
        out.append((op, arg))
        i += 1
    return out


def eliminate_dead_code(code):
    reachable = set()
    work = [0]
    while work:
        pc = work.pop()
        if pc in reachable or pc >= len(code):
            continue
        reachable.add(pc)
        op, arg = code[pc]
        if op == bc.JMP:
            continue
        if op == bc.JZ:
            work.append(arg)
        work.append(pc + 1)
    return [ins for i, ins in enumerate(code) if i in reachable]


def optimize(code):
    return eliminate_dead_code(fold_constants(code))


def optimize_with_stats(code):
    folded_code = fold_constants(code)
    out = eliminate_dead_code(folded_code)
    stats = {
        "folded": (len(code) - len(folded_code)) // 2,
        "eliminated": len(folded_code) - len(out),
    }
    return out, stats
