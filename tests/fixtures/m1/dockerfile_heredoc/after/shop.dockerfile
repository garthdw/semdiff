FROM python:3.13
RUN <<EOF
set -eu
pip install cart
pip install price
pip install report
EOF
COPY <<EOF /etc/cart.py
if region:
    load()
price()
EOF
