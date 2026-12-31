package WinPaths;
# Lets the msys Perl of Git for Windows write Windows paths, for OpenSSL's Configure with MSVC.
use strict; use warnings;
use Cwd (); use File::Glob ();
BEGIN { $^O = 'MSWin32' }
use File::Spec; use File::Spec::Win32; use File::Basename ();
sub w { my $p = shift; return $p unless defined $p; $p =~ s{^/([A-Za-z])(?=/|$)}{\U$1\E:}; $p }
no warnings qw(redefine once);
my %cwd = map { $_ => Cwd->can($_) } qw(getcwd cwd abs_path realpath);
{ no strict 'refs';
  *{"Cwd::$_"} = do { my $f = $cwd{$_}; sub { w($f->(@_)) } } for keys %cwd; }
{ my $g = \&File::Glob::bsd_glob;
  *File::Glob::bsd_glob = sub { my $p = shift; $p =~ tr{\\}{/}; $g->($p, @_) }; }
@File::Spec::ISA = ('File::Spec::Win32');
File::Basename::fileparse_set_fstype('MSWin32');
# What players get must not tell the folders of the PC that builds it. configdata.pm writes the makefile, in the
# folder of the source, and nothing is compiled yet:
# - OpenSSL compiles in where it looks for its settings, modules and engines. The plugin needs none, so name a folder
#   that only an administrator can make.
# - Microsoft's compiler gives a header its whole path in __FILE__. These three are all that use it.
sub change {
  my ($file, $from, $to) = @_;
  open my $in, '<:raw', $file or die "$file: $!";
  my $text = do { local $/; <$in> }; close $in;
  return unless $text =~ s{$from}{$to->()}ge;
  open my $out, '>:raw', $file or die "$file: $!"; print $out $text; close $out or die "$file: $!";
}
END {
  my $code = $?;
  if ($0 =~ m{(?:^|[\\/])configdata\.pm$} && -e 'include/openssl/macros.h') {
    change($_, qr/\b__FILE__\b/, sub { '"openssl"' })
      for map { "include/$_.h" } qw(openssl/macros internal/common internal/refcount);
    change('makefile', qr{(-D"(?:OPENSSL|ENGINES|MODULES)DIR=\\")[^"]*\\"}, sub { $1 . 'C:/Windows/no-openssl\\"' }) if -e 'makefile';
  }
  $? = $code;
}
1;
