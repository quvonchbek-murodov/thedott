// The dot of the logo takes the color of the state an agent is in, as the dots in the app do.
const states = [...document.querySelectorAll('.states button')];

if (states.length) {
  const show = (state) => {
    document.documentElement.dataset.state = state;
    states.forEach((button) => button.setAttribute('aria-pressed', button.dataset.state === state));
  };
  const timer = matchMedia('(prefers-reduced-motion: reduce)').matches ? 0 : setTimeout(show, 1800, 'waiting');
  states.forEach((button) => button.addEventListener('click', () => {
    clearTimeout(timer);
    show(button.dataset.state);
  }));
}

// Beside the list there is always a picture, so the open part only closes when another one opens.
document.querySelectorAll('.shelf summary').forEach((summary) => summary.addEventListener('click', (event) => {
  if (summary.parentElement.open && matchMedia('(min-width: 861px)').matches) {
    event.preventDefault();
  }
}));

// Marks the part of the documentation that is being read.
const links = new Map([...document.querySelectorAll('.contents a')].map((link) => [link.hash.slice(1), link]));

if (links.size) {
  const observer = new IntersectionObserver((entries) => {
    entries.filter((entry) => entry.isIntersecting).forEach((entry) => {
      links.forEach((link) => link.removeAttribute('aria-current'));
      links.get(entry.target.id).setAttribute('aria-current', 'true');
    });
  }, { rootMargin: '-10% 0px -80% 0px' });
  links.forEach((_, id) => observer.observe(document.getElementById(id)));
}
