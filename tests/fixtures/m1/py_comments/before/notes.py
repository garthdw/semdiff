# adds one
def add(value):
    return value + 1


# detached

def sub(value):
    return value - 1


class Box:
    # grows the box
    @staticmethod
    def grow(size):  # in place
        return size + 1
