namespace shop {
        function stream( self: Self, os: Stream ) {
            os.write( stringify( expr.m_arg ),
                expr.m_matcher.toString() );
        }

    run();
        function make( arg: A, matcher: M ) {
            build( stream, true, matcher.match( arg ) ); // note
            keep( matcher );
        }
}
