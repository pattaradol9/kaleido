# Builds the agent from source: `docker build -f crates/agent/Dockerfile -t kaleido-agent .`
# CI uses prebuilt binaries instead (see .github/workflows/agent.yml) and Dockerfile.release.
FROM rust:1-alpine AS build
# clang compiles the eBPF program that reads TLS plaintext; without it the agent builds but can't.
RUN apk add --no-cache musl-dev clang21
WORKDIR /src
# The workspace root is the desktop app, which has to be present for cargo to read the workspace;
# only the agent is built.
COPY . .
# Unwinding stays on: a panic on a malformed packet is caught and the capture carries on.
RUN CARGO_PROFILE_RELEASE_OPT_LEVEL=s cargo build --release --locked -p kaleido-agent

FROM scratch
COPY --from=build /src/target/release/kaleido-agent /kaleido-agent
ENTRYPOINT ["/kaleido-agent"]
