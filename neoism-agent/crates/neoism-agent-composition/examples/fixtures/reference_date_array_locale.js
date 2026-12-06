const d = new Date('2020-07-01T00:02:03.456Z');
const options = {timeZone:'America/New_York', dateStyle:'long'};
const nested = [1234.5, null, , [12000n, d], true];
const live = [{toLocaleString: (tag, o) => { live.push(o.month); return {toString: () => tag}; }}];
function failure(tag, o) { try { return d.toLocaleString(tag, o); } catch (e) { return e.message; } }
return [d.toLocaleDateString(['fr-FR','en'], options),
  d.toLocaleTimeString('en-GB', {timeZone:'UTC', hour12:false, hour:'numeric', minute:'2-digit', second:'numeric', get fractionalSecondDigits() { return {valueOf: () => 3}; }}),
  nested.toLocaleString('de-DE', options), live.toLocaleString('en', {month:'long'}),
  new Date('invalid').toLocaleTimeString('en', {timeZone:'UTC'}),
  failure(['en','bad_tag'], {}), failure('en', {timeZone:'Not/AZone'}), failure('en', {dateStyle:'full',year:'numeric'})];