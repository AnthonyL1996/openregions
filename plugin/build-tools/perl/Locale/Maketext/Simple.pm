package Locale::Maketext::Simple;
# Git for Windows' Perl leaves this out; Configure only needs plain messages from it.
use strict; use warnings;
sub import { no strict 'refs'; *{caller() . '::loc'} = sub { my ($t, @a) = @_; $t =~ s/%(\d+)/defined $a[$1-1] ? $a[$1-1] : ''/ge; $t }; }
1;
