"""The session engine you own. Keep the class and method names."""
import math

from .baseline import project, weights


class Session:
    def __init__(self, dim):
        self.dim = dim
        self.inputs = []

    def step(self, x):
        self.inputs.append(x)
        wq, wk, wv = weights(self.dim)
        q = project(wq, x)
        keys = [project(wk, t) for t in self.inputs]
        values = [project(wv, t) for t in self.inputs]
        scale = math.sqrt(self.dim)
        scores = [sum(a * b for a, b in zip(q, k)) / scale for k in keys]
        ex = [math.exp(s) for s in scores]
        z = sum(ex)
        probs = [e / z for e in ex]
        return [sum(p * v[j] for p, v in zip(probs, values)) for j in range(self.dim)]
