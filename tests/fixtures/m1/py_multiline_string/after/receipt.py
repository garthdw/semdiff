def receipt(name, total):
    return f"""
    Hi {name.title()},
    your total is {total:.2f}.
    Thanks for shopping with us.
    """


HELP = """
Usage: cart add ITEM [QUANTITY]
"""
