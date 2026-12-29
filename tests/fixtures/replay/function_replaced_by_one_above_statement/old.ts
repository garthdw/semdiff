namespace shop {
    run();
        function make( arg: A, matcher: M ) {
            build( true, matcher.match( arg ) ); // note
            keep( matcher );
        }
        function show( os: Stream ) {
            os.write( stringify( m_arg ),
                m_matcher.toString() );
        }
}
