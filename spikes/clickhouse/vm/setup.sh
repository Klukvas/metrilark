#!/bin/sh
# Runs inside this profile's disposable guest only; no host mounts exist.
set -eu
install -m 755 /home/spike/clickhouse /usr/local/bin/clickhouse
mkdir -p /etc/metrilark-powercut /var/lib/clickhouse /var/log/clickhouse
cat > /etc/metrilark-powercut/config.xml <<'XML'
<clickhouse>
  <logger><level>warning</level><log>/var/log/clickhouse/server.log</log><errorlog>/var/log/clickhouse/error.log</errorlog></logger>
  <path>/var/lib/clickhouse/</path><tmp_path>/var/lib/clickhouse/tmp/</tmp_path>
  <http_port>8123</http_port><listen_host>0.0.0.0</listen_host>
  <max_connections>32</max_connections><max_concurrent_queries>8</max_concurrent_queries>
  <max_server_memory_usage>@@MEMORY_BYTES@@</max_server_memory_usage>
  <mark_cache_size>16777216</mark_cache_size><uncompressed_cache_size>0</uncompressed_cache_size>
  <max_thread_pool_size>128</max_thread_pool_size><max_io_thread_pool_size>8</max_io_thread_pool_size>
  <background_pool_size>4</background_pool_size><background_schedule_pool_size>4</background_schedule_pool_size>
  <background_message_broker_schedule_pool_size>2</background_message_broker_schedule_pool_size>
  <background_distributed_schedule_pool_size>2</background_distributed_schedule_pool_size>
  <background_buffer_flush_schedule_pool_size>2</background_buffer_flush_schedule_pool_size>
  <merge_tree>
    <number_of_free_entries_in_pool_to_execute_mutation>2</number_of_free_entries_in_pool_to_execute_mutation>
    <number_of_free_entries_in_pool_to_lower_max_size_of_merge>2</number_of_free_entries_in_pool_to_lower_max_size_of_merge>
    <number_of_free_entries_in_pool_to_execute_optimize_entire_partition>2</number_of_free_entries_in_pool_to_execute_optimize_entire_partition>
  </merge_tree>
  <users_config>/etc/metrilark-powercut/users.xml</users_config>
  <default_profile>default</default_profile><default_database>default</default_database>
  <!-- Synthetic measurement evidence; production-role/privacy checks are separate. -->
  <text_log remove="1"/><query_thread_log remove="1"/><opentelemetry_span_log remove="1"/>
  <query_log>
    <database>system</database><table>query_log</table>
    <partition_by>toDate(event_date)</partition_by>
    <ttl>event_date + INTERVAL 7 DAY DELETE</ttl><settings>ttl_only_drop_parts=1</settings>
    <flush_interval_milliseconds>1000</flush_interval_milliseconds>
  </query_log>
  <timezone>UTC</timezone><mlock_executable>false</mlock_executable>
</clickhouse>
XML
cat > /etc/metrilark-powercut/users.xml <<'XML'
<clickhouse>
  <profiles><default><max_threads>@@CPUS@@</max_threads><max_memory_usage>1073741824</max_memory_usage><async_insert>0</async_insert><log_queries>1</log_queries><log_profile_events>1</log_profile_events><log_query_threads>0</log_query_threads><log_queries_probability>1</log_queries_probability><log_queries_min_query_duration_ms>0</log_queries_min_query_duration_ms><log_formatted_queries>0</log_formatted_queries></default></profiles>
  <users><default><password></password><networks><ip>0.0.0.0/0</ip></networks><profile>default</profile><quota>default</quota><access_management>1</access_management></default></users>
  <quotas><default><interval><duration>3600</duration><queries>0</queries><errors>0</errors><result_rows>0</result_rows><read_rows>0</read_rows><execution_time>0</execution_time></interval></default></quotas>
</clickhouse>
XML
cat > /etc/systemd/system/metrilark-powercut.service <<'UNIT'
[Unit]
Description=Synthetic ClickHouse powercut fixture
After=local-fs.target
[Service]
ExecStart=/usr/local/bin/clickhouse server --config-file=/etc/metrilark-powercut/config.xml
Restart=on-failure
LimitNOFILE=65536
MemoryMax=@@MEMORY_BYTES@@
MemorySwapMax=0
[Install]
WantedBy=multi-user.target
UNIT
# Preserve dirty guest pages long enough to test memory-loss sensitivity. This is
# applied to BOTH positive and negative experiments on exactly the same disk/cache.
cat > /etc/sysctl.d/99-metrilark-powercut.conf <<'SYSCTL'
vm.dirty_writeback_centisecs=@@DIRTY_WRITEBACK@@
vm.dirty_expire_centisecs=@@DIRTY_EXPIRE@@
SYSCTL
sysctl -p /etc/sysctl.d/99-metrilark-powercut.conf >/dev/null
systemctl daemon-reload
systemctl enable --now metrilark-powercut.service >/dev/null
