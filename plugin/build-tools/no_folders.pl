# perl no_folders.pl [-w WORD].. FILE..: does a DLL or a library of object files hold a folder name of the PC that built
# it, or WORD? Exit 1 when one does. The debug part of an object file always has some, and never gets into the DLL.
use strict; use warnings;
my @words;
while (@ARGV && $ARGV[0] eq '-w') { shift; push @words, quotemeta shift }
die "usage: no_folders.pl [-w WORD].. FILE..\n" unless @ARGV;
# The first part is BUILD_FOLDER of tools/player-zip/build_zips.py.
my $folder = join '|', '(?<![a-z])[a-z]:[\\\\/]+(?!program files|windows)[\\w .-]+[\\\\/]+\\w', '/(?:home|root|tmp|mnt|opt)/\\w', @words;
$folder = qr/$folder/ai;

sub parts {    # of one object file: every section but the debug ones
  my ($data) = @_;
  my ($machine, $count, undef, $symbols, $more, $extra) = unpack 'v v V V V v', $data;
  die "not an object file\n" unless $machine == 0x14c || $machine == 0x8664;
  my @parts;
  for my $n (0 .. $count - 1) {
    my ($name, undef, undef, $size, $at) = unpack 'a8 V V V V', substr $data, 20 + $extra + 40 * $n, 40;
    # a long name stands after the symbols
    $name = unpack 'Z*', substr $data, $symbols + 18 * $more + $1 if $name =~ m{^/(\d+)};
    push @parts, substr $data, $at, $size if $at && $name !~ /^\.debug/;
  }
  return @parts;
}

my $bad = 0;
for my $file (@ARGV) {
  open my $in, '<:raw', $file or die "$file: $!\n";
  my $data = do { local $/; <$in> }; close $in;
  my @parts = $data;
  if ($data =~ /^!<arch>\n/) {
    @parts = ();
    my $objects = 0;
    for (my $at = 8; $at + 60 <= length $data; ) {
      my ($name, $size) = (substr($data, $at, 16), substr($data, $at + 48, 10) + 0);
      # "/" and "//" are the lists of names
      if ($name !~ m{^//?\s}) { push @parts, parts(substr $data, $at + 60, $size); $objects++ }
      $at += 60 + $size + $size % 2;
    }
    die "$file: no object files\n" unless $objects;
  } elsif ($data !~ /^MZ/) { die "$file: neither a DLL nor a library\n" }
  my %seen;
  for (@parts) { while (/([ -~]{0,40}(?:$folder)[ -~]{0,120})/g) { $seen{$1}++ } }
  print STDERR "$file holds a folder name: $_\n" for sort keys %seen;
  $bad ||= %seen ? 1 : 0;
}
exit $bad;
