#!/usr/bin/perl
# NAMES=1: a stand-in for a dev server (npm run dev and the like) in dev's own network namespace.
# dev has perl-base but no python. Answers every request with one line, then closes.
#   perl tiny-http.pl <bind address> <port> <text>
use strict;
use warnings;
use IO::Socket::IP;

my ($addr, $port, $text) = @ARGV;
my $s = IO::Socket::IP->new(LocalHost => $addr, LocalPort => $port, Listen => 16, ReuseAddr => 1)
  or die "listen $addr:$port: $@\n";
while (my $c = $s->accept) {
  local $/ = "\r\n\r\n";
  my $head = <$c>;
  my $host = ($head // '') =~ /^Host:[ \t]*([^\r\n]*)/mi ? $1 : '';
  my $body = "$text host=$host\n";
  print $c "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: " . length($body)
    . "\r\nConnection: close\r\n\r\n$body";
  close $c;
}
