def greet(name, greeting="Hello"):
    return greeting + ", " + name


def shout(text, times=2, *, suffix="!"):
    return text.upper() * times + suffix


def pad(text, width):
    return text.ljust(width)


def new_name(value):
    return value + 1
