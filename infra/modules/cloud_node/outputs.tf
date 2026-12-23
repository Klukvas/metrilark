output "id" {
  value = hcloud_server.node.id
}

output "ipv4" {
  description = "Public IPv4 of the node."
  value       = hcloud_primary_ip.ipv4.ip_address
}

output "ipv6_network" {
  description = "Public IPv6 network of the node."
  value       = hcloud_primary_ip.ipv6.ip_network
}

output "ipv6_address" {
  description = "Public IPv6 address of the node (the first of its /64)."
  value       = hcloud_server.node.ipv6_address
}
