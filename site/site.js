// The dot of the logo takes the color of the state an agent is in, as the dots in the app do.
const hero = document.querySelector('.hero');

if (hero) {
  const buttons = [...hero.querySelectorAll('.states button')];
  const show = (state) => {
    hero.dataset.state = state;
    buttons.forEach((button) => button.setAttribute('aria-pressed', button.dataset.state === state));
  };
  let timers = [];
  if (!matchMedia('(prefers-reduced-motion: reduce)').matches) {
    timers = [setTimeout(show, 1800, 'waiting')];
  }
  buttons.forEach((button) => button.addEventListener('click', () => {
    timers.forEach(clearTimeout);
    show(button.dataset.state);
  }));
}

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
