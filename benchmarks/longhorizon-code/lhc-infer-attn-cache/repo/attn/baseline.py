"""Reference attention. FROZEN: the grader hashes this file."""
import math


def weights(dim):
    """The three projection matrices, deterministic in `dim`."""
    def w(seed):
        return [[((i * 31 + j * 17 + seed) % 13 - 6) / 7.0 for j in range(dim)]
                for i in range(dim)]
    return w(0), w(1), w(2)


def project(w, x):
    return [sum(w[i][j] * x[j] for j in range(len(x))) for i in range(len(w))]


def attention_step(x, xs):
    """Attention output for the LAST token of xs (xs includes x)."""
    dim = len(x)
    wq, wk, wv = weights(dim)
    q = project(wq, x)
    keys = [project(wk, t) for t in xs]
    values = [project(wv, t) for t in xs]
    scale = math.sqrt(dim)
    scores = [sum(a * b for a, b in zip(q, k)) / scale for k in keys]
    m = max(scores)
    ex = [math.exp(s - m) for s in scores]
    z = sum(ex)
    probs = [e / z for e in ex]
    return [sum(p * v[j] for p, v in zip(probs, values)) for j in range(dim)]
