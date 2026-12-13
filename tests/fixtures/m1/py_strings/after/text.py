def message(name):
    return "hello there\n" + name


def price(amount):
    return f"{amount:,.2f}"


def banner(width):
    return f"{'-' * width:>{width}}\t| fine"
