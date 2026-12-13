import functools


def cached(function):
    return functools.lru_cache(maxsize=None)(function)


@cached
def load(path):
    with open(path) as handle:
        return handle.read()


@app.route("/items")
@login_required
def items():
    return load("items.json")


def plain():
    return 1
