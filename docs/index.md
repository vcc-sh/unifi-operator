# unifi-operator

UniFi Network configuration as Kubernetes custom resources: a client generated from Ubiquiti's
Integration API document, an exporter that writes a site's configuration as YAML, and an
operator that reconciles custom resources against the console following Crossplane's
managed-resource conventions.

Unofficial. Not affiliated with or endorsed by Ubiquiti Inc.

- [Schemas and editor support](schemas.md): JSON schemas for every kind, and how to get
  completion and validation in VS Code, JetBrains and CI.
- [CRD reference](reference.md): every field of every kind, with the API document's
  descriptions.
- [Design](DESIGN.md): conventions, reconciliation, adoption, open questions.
- The repository README covers installation, `unifictl`, and the client library.
