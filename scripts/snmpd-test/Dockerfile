# Test-Agent für SNMP v2c (Community "public") und v3 (User "monv3", SHA/AES).
FROM alpine:3.20
RUN apk add --no-cache net-snmp net-snmp-tools
COPY snmpd.conf /etc/snmp/snmpd.conf
EXPOSE 161/udp
CMD ["snmpd", "-f", "-Lo", "-C", "-c", "/etc/snmp/snmpd.conf", "udp:161"]
