FROM golang:1.22-alpine AS builder

WORKDIR /build

COPY go.mod go.sum ./
RUN go mod download

COPY . .
ARG TARGETOS=linux
ARG TARGETARCH=amd64
RUN CGO_ENABLED=0 GOOS=${TARGETOS} GOARCH=${TARGETARCH} go build -trimpath -ldflags="-s -w" -o /out/feishu-gateway ./cmd/feishu-gateway

FROM alpine:3.20

RUN apk add --no-cache ca-certificates tzdata \
  && adduser -D -H -u 10001 -s /sbin/nologin appuser

COPY --from=builder /out/feishu-gateway /usr/local/bin/feishu-gateway

USER 10001:10001

EXPOSE 8790

ENTRYPOINT ["/usr/local/bin/feishu-gateway"]
