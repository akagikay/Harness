"""Assemble the tiny stack language into (op, arg) instructions.

    push 3          add|sub|mul|div|print|dup|pop|halt
    jmp <label>     jz <label>
    label <name>
"""
from . import bytecode as bc

OPS = {
    "add": bc.ADD, "sub": bc.SUB, "mul": bc.MUL, "div": bc.DIV, "print": bc.PRINT,
    "dup": bc.DUP, "pop": bc.POP, "halt": bc.HALT,
}


def compile_source(text):
    raw = []
    labels = {}
    for lineno, line in enumerate(text.splitlines(), 1):
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        parts = line.split()
        word = parts[0]
        if word == "label":
            if len(parts) != 2:
                raise ValueError("line %d: label needs a name" % lineno)
            if parts[1] in labels:
                raise ValueError("line %d: duplicate label %s" % (lineno, parts[1]))
            labels[parts[1]] = len(raw)
            continue
        if word == "push":
            raw.append((bc.PUSH, int(parts[1])))
        elif word in ("jmp", "jz"):
            raw.append((bc.JMP if word == "jmp" else bc.JZ, parts[1]))
        elif word in OPS:
            raw.append((OPS[word], None))
        else:
            raise ValueError("line %d: unknown instruction %r" % (lineno, word))
    code = []
    for op, arg in raw:
        if op in bc.JUMPS:
            if arg not in labels:
                raise ValueError("jump to unknown label %r" % arg)
            code.append((op, labels[arg]))
        else:
            code.append((op, arg))
    return code
