FROM alpine:3.20 AS build
RUN make cart price

{{ if .Debug }}
RUN make debug
{{ end }}

FROM alpine:3.20
COPY --from=build /cart /cart
