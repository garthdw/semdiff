FROM python:3.13
RUN <<EOF
set -e
pip install cart
pip install price
EOF
COPY <<EOF /etc/cart.py
if region:
    load()
    price()
EOF
