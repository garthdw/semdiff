function shade( near, far, count ) {
	If( scale.lessThan( 1 ), () => {
	} );

	// Each pass adds the light of one direction around the point.
	Loop( { start: int( 0 ), end: int( count ), type: 'int' }, ( { i } ) => {
		Loop( { end: int( steps ), type: 'int', name: 'j' }, ( { j } ) => {
			If( isValid( sample ).and( abs( delta.z ).lessThan( thickness ) ), () => {
			} );
		} );
	} );

}
