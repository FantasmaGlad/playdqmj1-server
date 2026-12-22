#!/usr/bin/env perl
use strict;
use warnings;
use Socket qw(:DEFAULT :addrinfo IPPROTO_IPV6 IPV6_V6ONLY IPV6_MULTICAST_HOPS IPV6_MULTICAST_IF inet_pton pack_sockaddr_in6);

my ($action, @arguments) = @ARGV;

sub address {
    my ($name, $port, $type) = @_;
    my ($error, $found) = getaddrinfo($name, $port, {flags => AI_NUMERICHOST | AI_NUMERICSERV, socktype => $type});
    die "$name: $error\n" if $error;
    return $found;
}

sub serve {
    my ($protocol, $local, $port) = @_;
    my $type = $protocol eq 'udp' ? SOCK_DGRAM : SOCK_STREAM;
    my $found = address($local, $port, $type);
    socket(my $server, $found->{family}, $type, 0) or die $!;
    setsockopt($server, SOL_SOCKET, SO_REUSEADDR, 1) or die $!;
    setsockopt($server, IPPROTO_IPV6, IPV6_V6ONLY, 1) or die $! if $found->{family} == AF_INET6;
    bind($server, $found->{addr}) or die "$local $port: $!";
    if ($type == SOCK_DGRAM) {
        my $data;
        while (defined(my $peer = recv($server, $data, 16, 0))) { send($server, $data, 0, $peer) }
        die $!;
    }
    listen($server, 16) or die $!;
    while (accept(my $client, $server)) { syswrite($client, 'x') }
    die $!;
}

sub probe {
    my ($protocol, $source, $target, $port) = @_;
    my $type = $protocol eq 'udp' ? SOCK_DGRAM : SOCK_STREAM;
    my ($from, $to) = (address($source, 0, $type), address($target, $port, $type));
    socket(my $client, $to->{family}, $type, 0) or die $!;
    setsockopt($client, SOL_SOCKET, SO_BROADCAST, 1) or die $!;
    bind($client, $from->{addr}) or die "$source: $!";
    local $SIG{ALRM} = sub { exit 1 };
    alarm 1;
    connect($client, $to->{addr}) or exit 1;
    if ($type == SOCK_DGRAM) { send($client, 'x', 0) or exit 1 }
    my $data;
    exit(defined(recv($client, $data, 1, 0)) && length $data ? 0 : 1);
}

sub advertise {
    my ($interface) = @_;
    socket(my $raw, AF_INET6, SOCK_RAW, getprotobyname('ipv6-icmp') // 58) or die $!;
    setsockopt($raw, IPPROTO_IPV6, IPV6_MULTICAST_HOPS, 255) or die $!;
    setsockopt($raw, IPPROTO_IPV6, IPV6_MULTICAST_IF, pack('i', $interface)) or die $!;
    my $message = pack('CCn CCn N N', 134, 0, 0, 64, 0, 1800, 0, 0);
    send($raw, $message, 0, pack_sockaddr_in6(0, inet_pton(AF_INET6, 'ff02::1'), $interface)) or die $!;
}

sub hold {
    my ($port, $seconds) = @_;
    my $found = address('127.0.0.1', $port, SOCK_STREAM);
    socket(my $server, $found->{family}, SOCK_STREAM, 0) or die $!;
    setsockopt($server, SOL_SOCKET, SO_REUSEADDR, 1) or die $!;
    bind($server, $found->{addr}) or die "$port: $!";
    listen($server, 1) or die $!;
    accept(my $client, $server) or die $!;
    while (defined(my $line = readline $client)) { last if $line eq "\r\n" }
    syswrite($client, "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n");
    sleep $seconds;
    syswrite($client, "still open\n");
}

{hold => \&hold, serve => \&serve, probe => \&probe, advertise => \&advertise}->{$action}->(@arguments);
