# syntax=docker/dockerfile:1
ARG GO_VERSION=1.23

# Build the cart.
FROM golang:${GO_VERSION}-alpine AS build
WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY . .
RUN go build -o /out/cart ./cmd/cart

FROM node:22 AS assets
WORKDIR /web
COPY web/package.json .
RUN npm ci
RUN npm run build

FROM python:3.12 AS report
RUN pip install report
CMD ["report"]

FROM alpine:3.19
RUN apk add --no-cache ca-certificates \
    curl \
    tzdata
COPY --from=build /out/cart /bin/cart
COPY --from=assets /web/dist /srv
EXPOSE 8080
ENTRYPOINT ["/bin/cart"]
