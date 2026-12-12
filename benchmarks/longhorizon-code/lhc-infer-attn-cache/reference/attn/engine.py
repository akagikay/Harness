"""Session engine with a KV cache: projections are computed once per token."""
import math

from .baseline import project, weights


class Session:
    def __init__(self, dim):
        self.dim = dim
        self.wq, self.wk, self.wv = weights(dim)
        self.keys = []
        self.values = []

    def step(self, x):
        q = project(self.wq, x)
        self.keys.append(project(self.wk, x))
        self.values.append(project(self.wv, x))
        scale = math.sqrt(self.dim)
        scores = [sum(a * b for a, b in zip(q, k)) / scale for k in self.keys]
        m = max(scores)
        ex = [math.exp(s - m) for s in scores]
        z = sum(ex)
        probs = [e / z for e in ex]
        return [sum(p * v[j] for p, v in zip(probs, self.values)) for j in range(self.dim)]
