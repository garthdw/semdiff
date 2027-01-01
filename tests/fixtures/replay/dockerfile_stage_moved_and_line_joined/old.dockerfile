FROM alpine
RUN adduser cart
COPY --from=builder /app /app
# The prices aren't in the image.
# Mount them
# at PRICES.
USER cart
ENV PATH="/app/bin:$PATH" \
    REGION=1 \
    PRICES=/prices
EXPOSE 1080
RUN cart \
    --all
CMD ["cart"]
FROM alpine AS builder
ENV CACHE=true \
    QUIET=1 \

RUN apk add make
# Needs the whole shop.

WORKDIR /app
COPY Makefile prices.mk ./
RUN make prices
COPY shop ./shop
RUN make cart


