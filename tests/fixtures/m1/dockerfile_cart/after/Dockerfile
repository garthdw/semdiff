# syntax=docker/dockerfile:1
ARG GO_VERSION=1.24
ARG REGION=eu

# Build the cart.
FROM golang:${GO_VERSION}-alpine AS build
WORKDIR /src
COPY go.mod go.sum ./
RUN --mount=type=cache,target=/go/pkg go mod download
COPY . .
RUN go build -trimpath -o /out/cart ./cmd/cart

FROM node:22 AS web
WORKDIR /web
COPY web/package.json .
RUN npm ci
RUN npm run build

FROM golang:1.24 AS lint
RUN go vet ./...

FROM alpine:3.20
RUN apk add --no-cache ca-certificates \
    curl \
    jq \
    tzdata
COPY --from=build /out/cart /bin/cart
COPY --from=web /web/dist /srv
USER cart
EXPOSE 8080
ENTRYPOINT ["/bin/cart", "--serve"]
