"""Stack machine interpreter. Correct by construction; the optimizer must not
change what it prints."""
from . import bytecode as bc


def trunc_div(a, b):
    q = abs(a) // abs(b)
    return q if (a >= 0) == (b >= 0) else -q


def run(code):
    stack, out, pc = [], [], 0
    while pc < len(code):
        op, arg = code[pc]
        pc += 1
        if op == bc.PUSH:
            stack.append(arg)
        elif op in bc.ARITH:
            b, a = stack.pop(), stack.pop()
            if op == bc.ADD:
                stack.append(a + b)
            elif op == bc.SUB:
                stack.append(a - b)
            elif op == bc.MUL:
                stack.append(a * b)
            else:
                if b == 0:
                    out.append("DIV0")
                    stack.append(0)
                else:
                    stack.append(trunc_div(a, b))
        elif op == bc.PRINT:
            out.append(str(stack.pop()))
        elif op == bc.DUP:
            stack.append(stack[-1])
        elif op == bc.POP:
            stack.pop()
        elif op == bc.JMP:
            if not 0 <= arg < len(code):
                raise IndexError("jump target %d out of range (len %d)" % (arg, len(code)))
            pc = arg
        elif op == bc.JZ:
            if not 0 <= arg < len(code):
                raise IndexError("jump target %d out of range (len %d)" % (arg, len(code)))
            if stack.pop() == 0:
                pc = arg
        elif op == bc.HALT:
            return out
    return out
