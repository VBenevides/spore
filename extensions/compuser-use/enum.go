package computeruse

import "encoding/json/v2"

func enumString(b []byte, allowed ...string) (string, error) {
	var s string
	if json.Unmarshal(b, &s) != nil {
		return "", Rejected(InvalidRequest)
	}
	for _, a := range allowed {
		if a == s {
			return s, nil
		}
	}
	return "", Rejected(InvalidRequest)
}
func (v *Tool) UnmarshalJSON(b []byte) error {
	s, e := enumString(b, string(ToolSession), string(ToolObserve), string(ToolExecute))
	*v = Tool(s)
	return e
}
func (v *Mode) UnmarshalJSON(b []byte) error {
	s, e := enumString(b, string(Desktop))
	*v = Mode(s)
	return e
}
func (v *Access) UnmarshalJSON(b []byte) error {
	s, e := enumString(b, string(ReadOnly), string(ReadWrite))
	*v = Access(s)
	return e
}
func (v *Delivery) UnmarshalJSON(b []byte) error {
	s, e := enumString(b, string(Foreground), string(Background))
	*v = Delivery(s)
	return e
}
func (v *Button) UnmarshalJSON(b []byte) error {
	s, e := enumString(b, string(Left), string(Middle), string(Right))
	*v = Button(s)
	return e
}
func (v *SessionState) UnmarshalJSON(b []byte) error {
	s, e := enumString(b, string(Created), string(Authorizing), string(Ready), string(Observing), string(Executing), string(Cancelling), string(Closed), string(Failed))
	*v = SessionState(s)
	return e
}
func (v *ErrorCode) UnmarshalJSON(b []byte) error {
	s, e := enumString(b, string(PermissionDenied), string(ApprovalRequired), string(Unsupported), string(BackgroundUnavailable), string(TargetNotFound), string(StaleSnapshot), string(StaleFrame), string(TargetChanged), string(InputBusy), string(UserIntervened), string(Timeout), string(OutcomeUnknown), string(Cancelled), string(Internal), string(InvalidRequest), string(IncompatibleVersion))
	*v = ErrorCode(s)
	return e
}
