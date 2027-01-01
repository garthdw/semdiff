FROM alpine AS base
RUN apk add curl

# The cart.
ENV REGION=eu
FROM base AS cart
CMD ["cart"]
