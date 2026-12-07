# Runtime image. The binaries are static (musl), built by CI (see .github/workflows/publish.yml)
# and staged under dist/ for the architecture being built; this file only packages them.
# distroless/static carries CA certificates, tzdata and nothing else.
FROM gcr.io/distroless/static-debian12:nonroot
COPY dist/unifi-operator /usr/local/bin/unifi-operator
COPY dist/unifictl /usr/local/bin/unifictl
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/unifi-operator"]
CMD ["run"]
