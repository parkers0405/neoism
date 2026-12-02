function failure(options) {
  try { return (1).toLocaleString('en', options); } catch (e) { return e.message; }
}
return [
  (12345.6789).toLocaleString(['de-DE', 'fr']),
  (900719925474099312345n).toLocaleString('hi-IN'),
  (123).toLocaleString('en-u-nu-arab', {numberingSystem:'deva', minimumIntegerDigits:5, useGrouping:false}),
  (1.125).toLocaleString('en', {minimumFractionDigits:2, maximumFractionDigits:2, roundingIncrement:25, roundingMode:'halfEven'}),
  (-0).toLocaleString('en', {signDisplay:'negative'}),
  (12).toLocaleString({1:'en', length:2}, {get minimumIntegerDigits() { return {valueOf: () => 3}; }}),
  (123).toLocaleString('en', {maximumSignificantDigits:2, minimumFractionDigits:101}),
  (1).toLocaleString('en', {minimumFractionDigits:100}).length,
  failure({minimumFractionDigits:101}), failure({style:'currency'}), failure({notation:'compact'}),
  failure({style:'percent', signDisplay:'invalid'})
];