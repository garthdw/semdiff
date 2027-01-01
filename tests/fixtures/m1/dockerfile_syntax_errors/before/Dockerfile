FROM alpine:3.19 AS build
RUN make cart

{{ if .Debug }}
RUN make debug
{{ end }}

FROM alpine:3.19
COPY --from=build /cart /cart
