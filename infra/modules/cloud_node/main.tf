# One Hetzner Cloud node with fixed primary IPs (4-09 S3). Provider backups are
# off and not a variable: the visitor salt lives in an UNLOGGED table and must
# never land in a provider backup or snapshot (ADR-0005 п. 3, ADR-0009).
resource "hcloud_primary_ip" "ipv4" {
  name              = "${var.name}-ipv4"
  type              = "ipv4"
  location          = var.location
  auto_delete       = false
  delete_protection = var.protected
  labels            = var.labels
}

resource "hcloud_primary_ip" "ipv6" {
  name              = "${var.name}-ipv6"
  type              = "ipv6"
  location          = var.location
  auto_delete       = false
  delete_protection = var.protected
  labels            = var.labels
}

resource "hcloud_server" "node" {
  name               = var.name
  server_type        = var.server_type
  image              = var.image
  location           = var.location
  backups            = false
  ssh_keys           = var.ssh_key_ids
  user_data          = var.user_data
  delete_protection  = var.protected
  rebuild_protection = var.protected
  labels             = merge(var.labels, { "metrilark-fw" = var.firewall_selector })

  public_net {
    ipv4_enabled = true
    ipv4         = hcloud_primary_ip.ipv4.id
    ipv6_enabled = true
    ipv6         = hcloud_primary_ip.ipv6.id
  }
}
