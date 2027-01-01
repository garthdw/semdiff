FROM alpine AS base
RUN apk add curl

# The cart.
FROM base AS cart
CMD ["cart"]
