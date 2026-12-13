# adds two
def add(value):
    return value + 2


# detached again

def sub(value):
    return value - 1


class Box:
    # grows the box a lot
    @staticmethod
    def grow(size):  # copy
        return size + 2
