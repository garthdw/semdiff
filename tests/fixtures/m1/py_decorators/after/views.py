import functools


def cached(function):
    return functools.lru_cache(maxsize=None)(function)


@cached
def load(path):
    with open(path) as handle:
        return handle.read()


@app.route("/items", methods=["GET"])
def items():
    return load("items.json")


@cached
def plain():
    return 1
