"""Opcode constants and names."""

PUSH, ADD, SUB, MUL, DIV, PRINT, JMP, JZ, DUP, POP, HALT = range(11)

NAMES = {
    PUSH: "PUSH", ADD: "ADD", SUB: "SUB", MUL: "MUL", DIV: "DIV", PRINT: "PRINT",
    JMP: "JMP", JZ: "JZ", DUP: "DUP", POP: "POP", HALT: "HALT",
}

ARITH = {ADD, SUB, MUL, DIV}
JUMPS = {JMP, JZ}


def name(op):
    return NAMES.get(op, str(op))
