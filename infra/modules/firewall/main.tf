# Hetzner Cloud Firewall of one node role (4-09 S3, ADR-0009 «Сеть между
# узлами»): inbound deny by default; 80/443 for Caddy, SSH from the operator,
# WireGuard from the other nodes, Tang from the main node only. Database,
# metrics and log ports never open here: they live inside WireGuard. nftables
# on the node is the second layer (S13). Applies by label, so the plan shows
# which servers it covers.
locals {
  wireguard_port = "51820"
  tang_port      = "7500"
}

resource "hcloud_firewall" "node" {
  name = var.name

  dynamic "rule" {
    for_each = var.public_web ? ["80", "443"] : []
    content {
      description = "Caddy"
      direction   = "in"
      protocol    = "tcp"
      port        = rule.value
      source_ips  = ["0.0.0.0/0", "::/0"]
    }
  }

  rule {
    description = "SSH from the operator"
    direction   = "in"
    protocol    = "tcp"
    port        = "22"
    source_ips  = var.operator_cidrs
  }

  dynamic "rule" {
    for_each = length(var.wireguard_peers) > 0 ? [var.wireguard_peers] : []
    content {
      description = "WireGuard from the other nodes"
      direction   = "in"
      protocol    = "udp"
      port        = local.wireguard_port
      source_ips  = rule.value
    }
  }

  dynamic "rule" {
    for_each = length(var.tang_clients) > 0 ? [var.tang_clients] : []
    content {
      description = "Tang for the main node's Clevis unlock"
      direction   = "in"
      protocol    = "tcp"
      port        = local.tang_port
      source_ips  = rule.value
    }
  }

  apply_to {
    label_selector = "metrilark-fw=${var.selector}"
  }
}
