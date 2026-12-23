# DNS of one environment (4-09 S5, D-4): Hetzner DNS through the hcloud
# provider, so no new provider or account. The zone lives in its own Hetzner
# project: a project token reaches only that project, which makes the token
# Caddy holds for ACME DNS-01 a one-zone token (K-10).
#
# ingest. has an A and an AAAA record on each node: browsers and the server
# SDK try the other address when one node is down (ADR-0009 «Reverse proxy и
# TLS»), and a short TTL keeps a later change quick. The cabinet and /api
# (app.) live on the main node only.
locals {
  ingest_ttl  = 60
  default_ttl = 3600
}

resource "hcloud_zone" "zone" {
  name              = var.zone
  mode              = "primary"
  ttl               = local.default_ttl
  delete_protection = var.protected
}

resource "hcloud_zone_rrset" "ingest_a" {
  zone              = hcloud_zone.zone.name
  name              = "ingest"
  type              = "A"
  ttl               = local.ingest_ttl
  change_protection = var.protected
  records           = [{ value = var.main_ipv4 }, { value = var.secondary_ipv4 }]
}

resource "hcloud_zone_rrset" "ingest_aaaa" {
  zone              = hcloud_zone.zone.name
  name              = "ingest"
  type              = "AAAA"
  ttl               = local.ingest_ttl
  change_protection = var.protected
  records           = [{ value = var.main_ipv6 }, { value = var.secondary_ipv6 }]
}

resource "hcloud_zone_rrset" "app_a" {
  zone              = hcloud_zone.zone.name
  name              = "app"
  type              = "A"
  ttl               = local.default_ttl
  change_protection = var.protected
  records           = [{ value = var.main_ipv4 }]
}

resource "hcloud_zone_rrset" "app_aaaa" {
  zone              = hcloud_zone.zone.name
  name              = "app"
  type              = "AAAA"
  ttl               = local.default_ttl
  change_protection = var.protected
  records           = [{ value = var.main_ipv6 }]
}

# Only Let's Encrypt may issue, and no wildcard at all.
resource "hcloud_zone_rrset" "caa" {
  zone              = hcloud_zone.zone.name
  name              = "@"
  type              = "CAA"
  ttl               = local.default_ttl
  change_protection = var.protected
  records = [
    { value = "0 issue \"letsencrypt.org\"" },
    { value = "0 issuewild \";\"" },
  ]
}

resource "hcloud_zone_rrset" "status" {
  count             = var.status_page_target == null ? 0 : 1
  zone              = hcloud_zone.zone.name
  name              = "status"
  type              = "CNAME"
  ttl               = local.default_ttl
  change_protection = var.protected
  records           = [{ value = var.status_page_target }]
}
