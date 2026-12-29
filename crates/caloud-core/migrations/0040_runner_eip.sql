-- Info: (20261229 - Luphia) FR-OPS-46 同一群組的 ENI 私址只能對應一個 EIP。
CREATE UNIQUE INDEX runner_eip_binding ON ip_addresses(location, bind_address)
WHERE location <> 'edge' AND bind_address IS NOT NULL;
